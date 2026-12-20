import { Banner } from '../../design/components'
import { useRef, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'

import { useNavigate } from 'react-router-dom'
import type { ReadinessCheckItem } from '@researchos/shared'
import { Badge, Button, ErrorState, Modal, ProgressBar, Skeleton } from '../../design/components'
import { kanbanApi } from '../kanban/api'
import { routeHref } from '../../routes'
import { ipc } from '../../lib/ipc'
import { queryKeys } from '../../lib/query'
import { useT } from '../../i18n'
import { ideasApi } from './api'
import styles from './ideas.module.css'

export interface ReadinessPanelProps {
  readonly projectId: string
  readonly ideaId: string
}

/**
 * Readiness tab: the deterministic R-01…R-06 audit for this idea. Read-only —
 * suggestions explain the gap; creating tasks is not offered here.
 */
export function ReadinessPanel({ projectId, ideaId }: ReadinessPanelProps): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const client = useQueryClient()
  const [selected, setSelected] = useState<ReadinessCheckItem | null>(null)
  const [title, setTitle] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const inFlight = useRef(false)
  const suggestions = useQuery({
    queryKey: ['project', projectId, 'taskSuggestions', ideaId],
    queryFn: () => ipc.invoke('project.taskSuggestions', {projectId, ideaId})
  })
  const openTask = (id: string): void => {
    const href = routeHref('task', {projectId, entityId: id})
    if (href) navigate(href)
  }
  const create = async (): Promise<void> => {
    if (!selected || !title.trim() || inFlight.current) return
    inFlight.current = true
    const item = selected
    setBusy(true)
    setError('')
    try {
      const labels = [item.rule, ideaId.replaceAll('-', ''), ...(item.experimentId ? [item.experimentId.replaceAll('-', '')] : [])]
      let cursor: string | undefined
      let id: string | undefined
      do {
        const page = await kanbanApi.list(projectId, {labels, cursor})
        const existing = page.items.find((task) => !task.completedAt && !task.archivedAt)
        id = existing?.id
        cursor = page.nextCursor ?? undefined
      } while (!id && cursor)
      if (!id) {
        const task = await kanbanApi.createTask({projectId, title: title.trim(), priority: item.priority, labels, descriptionMd: item.summary})
        id = task.id
      }
      // Each link is idempotent; a failed linkage can be retried against the same task label set.
      await kanbanApi.addLink(projectId, id, 'related_to', 'idea', ideaId)
      if (item.experimentId) await kanbanApi.addLink(projectId, id, 'related_to', 'experiment', item.experimentId)
      await client.invalidateQueries({queryKey: queryKeys.kanban.all(projectId)})
      setSelected(null)
      openTask(id)
    } catch (cause) { setError(String(cause)) }
    finally { inFlight.current = false; setBusy(false) }
  }
  const readiness = useQuery({
    queryKey: ['project', projectId, 'readiness', ideaId],
    queryFn: () => ideasApi.readiness(projectId, ideaId)
  })

  if (readiness.isPending) return <Skeleton rows={4} />
  if (readiness.isError) {
    return (
      <ErrorState
        title={t('pages.readiness.failed')}
        message={readiness.error instanceof Error ? readiness.error.message : undefined}
        onRetry={() => void readiness.refetch()}
        retryLabel={t('pages.ideas.retry')}
      />
    )
  }

  const checks = readiness.data.ideas.find((item) => item.ideaId === ideaId)
  if (checks === undefined) {
    return (
      <section className={styles.panel}>
        <h2 className={styles.sectionTitle}>{t('pages.readiness.title')}</h2>
        <p className={styles.muted}>{t('pages.ideas.readiness_not_audited')}</p>
      </section>
    )
  }

  const complete = checks.items.length === 0

  return (
    <section className={styles.panel}>
      <div className={styles.panelHead}>
        <h2 className={styles.sectionTitle}>{t('pages.readiness.title')}</h2>
        <Badge tone={complete ? 'success' : 'warning'}>
          {t('pages.readiness.badge_complete', { passed: checks.passed, total: checks.total })}
        </Badge>
      </div>
      <ProgressBar
        value={checks.total === 0 ? 100 : (checks.passed / checks.total) * 100}
        label={t('pages.readiness.idea_complete', { passed: checks.passed, total: checks.total })}
      />
      <p className={styles.muted}>
        {complete
          ? t('pages.readiness.no_gaps')
          : t('pages.readiness.idea_gaps', { count: checks.items.length })}
      </p>

      {checks.items.length > 0 && (
        <ul className={styles.readinessList}>
          {checks.items.map((item) => (
            <li key={`${item.rule}-${item.experimentId ?? item.ideaId ?? ''}`} className={styles.readinessItem}>
              <Badge tone="neutral">{item.rule}</Badge>
              <Badge tone={item.priority === 'high' ? 'danger' : 'warning'}>{item.priority}</Badge>
              <div className={styles.readinessText}>
                <p className={styles.readinessSummary}>{item.summary}</p>
                <p className={styles.muted}>{item.suggestion}</p>
                <Button size="sm" disabled={busy} onClick={() => {
                  const suggestion = suggestions.data?.find((suggestion) => suggestion.rule === item.rule && suggestion.targetEntity.id === item.targetEntity.id)
                  setSelected(item)
                  setTitle(suggestion?.title ?? item.suggestion)
                  setError('')
                }}>{t('pages.ideas.create_gap_task')}</Button>
              </div>
            </li>
          ))}
        </ul>
      )}
      {error && selected === null && <Banner tone="danger">{error}</Banner>}
      <Modal open={selected !== null} title={t('pages.ideas.create_gap_task')} onClose={() => !busy && setSelected(null)} footer={<Button disabled={busy || !title.trim()} onClick={() => void create()}>{t('pages.ideas.add_confirm')}</Button>}>
        <input className={styles.textarea} value={title} onChange={(event) => setTitle(event.target.value)} aria-label={t('pages.ideas.create_gap_task')} />
        {error && <Banner tone="danger">{error}</Banner>}
      </Modal>
    </section>
  )
}