import { useState } from 'react'
import { Link, useNavigate } from 'react-router-dom'
import type { WeeklyDigest } from '@researchos/shared'
import { ipc } from '../../lib/ipc'
import { resolveEvidenceHref } from '../ideas/evidence-link'
import { entityRoute } from '../ideas/model'

import { Badge, Banner, Card, EmptyState, ErrorState, Mono, Skeleton, Table } from '../../design/components'
import { useI18n, useT } from '../../i18n'
import { formatInstant } from './weekly-format'
import styles from './weekly.module.css'

export interface DigestPanelProps {
  readonly projectId: string
  readonly digest: WeeklyDigest | undefined
  readonly loading: boolean
  readonly error: unknown
  readonly onRetry: () => void
}

const ACTOR_KEYS: Readonly<Record<string, string>> = {
  user: 'pages.weekly_review.actor_user',
  mcp: 'pages.weekly_review.actor_mcp',
  ai: 'pages.weekly_review.actor_ai'
}

/**
 * DigestPanel is the evidence behind the report: the same activity digest the
 * generator reads, with the blocked tasks and next-week candidates that feed
 * the Checks panel. Nothing here is recomputed from the body.
 */
export function DigestPanel({ projectId, digest, loading, error, onRetry }: DigestPanelProps): JSX.Element {
  const t = useT()
  const { language } = useI18n()
  const navigate = useNavigate()
  const [sourceError, setSourceError] = useState<string | null>(null)

  const openSource = async (type: string, id: string) => {
    setSourceError(null)
    try {
      if (type === 'snapshot') {
        const snapshot = await ipc.invoke('experiments.snapshots.get', { projectId, snapshotId: id })
        const path = entityRoute({ type: snapshot.targetType, id: snapshot.targetId }, projectId)
        if (path) navigate(path + '?view=snapshots&snapshot=' + encodeURIComponent(id))
      } else {
        const path = await resolveEvidenceHref(projectId, id)
        if (path) navigate(path)
      }
    } catch (cause) {
      setSourceError(cause instanceof Error ? cause.message : String(cause))
    }
  }

  const source = (ref: { type: string; id: string; broken?: boolean }, label: string) => {
    if (ref.broken || !ref.id) return label
    if (ref.type === 'evidence' || ref.type === 'snapshot') {
      return <button type="button" className={styles.digestLink} onClick={() => void openSource(ref.type, ref.id)}>{label}</button>
    }
    const path = entityRoute(ref, projectId)
    return path ? <Link className={styles.digestLink} to={path}>{label}</Link> : label
  }

  if (error !== null && error !== undefined) {
    return (
      <ErrorState
        title={t('pages.weekly_review.banner_problem')}
        message={error instanceof Error ? error.message : String(error)}
        retryLabel={t('pages.weekly_review.btn_reload')}
        onRetry={onRetry}
      />
    )
  }
  if (loading || digest === undefined) return <Skeleton rows={5} />

  const sectionTitles = new Map(digest.sections.map((section) => [section.key, section.title]))
  const items = digest.sections.flatMap((section) =>
    section.items.map((item) => ({ section: section.key, item }))
  )

  if (items.length === 0) {
    return (
      <EmptyState
        title={t('pages.weekly_review.digest_empty_title')}
        description={t('pages.weekly_review.digest_empty_reason')}
      />
    )
  }

  return (
    <Card>
      <div className={styles.dialogGrid}>
        {sourceError && <Banner tone="danger">{sourceError}</Banner>}
      <div className={styles.row}>
        <Badge tone="info">{t('pages.weekly_review.metric_events')}</Badge>
        <span className={styles.mono}>{digest.eventCount}</span>
        <span className={styles.mono}>{digest.timeZone}</span>
      </div>
      {digest.truncated && (
        <Banner tone="warning" title={t('pages.weekly_review.digest_truncated')} />
      )}
      <Table
        label={t('pages.weekly_review.tab_digest')}
        columns={[
          t('pages.weekly_review.col_time'),
          t('pages.weekly_review.col_section'),
          t('pages.weekly_review.col_summary'),
          t('pages.weekly_review.col_actor')
        ]}
      >
        {items.map(({ section, item }) => (
          <tr key={`${item.type}:${item.id}:${item.kind}`}>
            <td>
              <Mono>{formatInstant(item.lastAt, language, digest.timeZone)}</Mono>
            </td>
            <td>{sectionTitles.get(section) ?? section}</td>
            <td>
              {source(item, item.summary)}
              {item.detail !== '' && <span className={styles.excerpt}> {item.detail}</span>}
            </td>
            <td>{t(ACTOR_KEYS[item.actor] ?? 'pages.weekly_review.actor_user')}</td>
          </tr>
        ))}
      </Table>
      <div>
        <h3 className={styles.sectionTitle}>{t('pages.weekly_review.digest_blocked_title')}</h3>
        {digest.blocked.length === 0 ? (
          <p className={styles.emptyLine}>—</p>
        ) : (
          <ul className={styles.list}>
            {digest.blocked.map((task) => (
              <li key={`${task.type}:${task.id}:${task.state}`}>{source(task, task.title)} · {t(task.state === 'period' ? 'pages.weekly_review.blocked_period' : 'pages.weekly_review.blocked_current')} · {task.reason || t('pages.weekly_review.blocked_unknown')} {task.nextStep} {task.reviewDate}</li>
            ))}
          </ul>
        )}
      </div>
      <div>
        <h3 className={styles.sectionTitle}>{t('pages.weekly_review.digest_planned_title')}</h3>
        {digest.planned.length === 0 ? (
          <p className={styles.emptyLine}>—</p>
        ) : (
          <ul className={styles.list}>
            {digest.planned.map((task) => (
              <li key={`${task.type}:${task.id}`}>
                {source(task, task.title)}
                {task.deadline !== null && <span className={styles.mono}> · {task.deadline}</span>}
              </li>
            ))}
          </ul>
        )}
      </div>
        <span className={styles.mono}>
          {formatInstant(digest.collectedAt, language, digest.timeZone)} · {digest.digestHash}
        </span>
      </div>
    </Card>
  )
}
