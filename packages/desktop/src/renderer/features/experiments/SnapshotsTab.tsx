import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { useSearchParams } from 'react-router-dom'

import type { TargetRef } from '@researchos/shared'

import {
  Badge,
  Button,
  Card,
  EmptyState,
  ErrorState,
  Skeleton
} from '../../design/components'
import { useT } from '../../i18n'
import { experimentsApi } from './api'
import { CompareSnapshotsDialog } from './CompareSnapshotsDialog'
import { SnapshotDetailPanel } from './SnapshotDetailPanel'
import { formatTime, shortSha } from './model'
import styles from './experiments.module.css'

export interface SnapshotsTabProps {
  readonly projectId: string
  readonly target: TargetRef
  readonly onOpenReference: (href: string) => void
}

function kindKey(kind: string | null): string {
  if (kind === 'results') return 'pages.experiments.kind_results'
  if (kind === 'outline') return 'pages.experiments.kind_outline'
  return 'pages.experiments.value_none'
}

/**
 * Append-only analysis history. A snapshot can be read and compared but never
 * edited or removed; the newest analysis is only the newest row, not a
 * replacement for the older ones.
 */
export function SnapshotsTab({
  projectId,
  target,
  onOpenReference
}: SnapshotsTabProps): JSX.Element {
  const t = useT()
  const [searchParams, setSearchParams] = useSearchParams()
  const [selection, setSelection] = useState<readonly string[]>([])
  const [compareOpen, setCompareOpen] = useState(false)

  const listQuery = useQuery({
    queryKey: ['experiments', projectId, 'snapshots', target.kind, target.id, 'all'],
    queryFn: () => experimentsApi.snapshots(projectId, target, { limit: 200 })
  })

  const snapshots = listQuery.data ?? []
  const selectedId = searchParams.get('snapshot') || snapshots[0]?.id

  const detailQuery = useQuery({
    queryKey: ['experiments', projectId, 'snapshot', selectedId ?? 'none'],
    queryFn: () => experimentsApi.snapshot(projectId, selectedId as string),
    enabled: selectedId !== undefined
  })
  const detail = detailQuery.data
  const matches = detail !== undefined && detail.id === selectedId &&
    detail.targetType === target.kind && detail.targetId === target.id

  const toggleSelection = (id: string): void => {
    setSelection((currentSelection) => {
      if (currentSelection.includes(id)) return currentSelection.filter((item) => item !== id)
      if (currentSelection.length >= 2) return [currentSelection[1] as string, id]
      return [...currentSelection, id]
    })
  }

  if (listQuery.isPending) {
    return <Skeleton rows={6} />
  }

  if (listQuery.isError) {
    return (
      <ErrorState
        title={t('pages.experiments.toast_history_failed')}
        message={listQuery.error instanceof Error ? listQuery.error.message : undefined}
        onRetry={() => void listQuery.refetch()}
        retryLabel={t('pages.experiments.btn_refresh')}
      />
    )
  }

  if (selectedId === undefined) {
    return (
      <EmptyState
        title={t('pages.experiments.history_empty_title')}
        description={t('pages.experiments.history_empty_reason')}
      />
    )
  }

  return (
    <div className={styles.panel}>
      <Card
        title={t('pages.experiments.tab_history')}
        actions={
          <Button
            variant="secondary"
            size="sm"
            onClick={() => setCompareOpen(true)}
            disabled={selection.length !== 2}
          >
            {t('pages.experiments.snapshot_compare_title')}
          </Button>
        }
      >
        <p className={styles.reason}>{t('pages.experiments.history_append_note')}</p>
        <div className={styles.snapshotList}>
          {snapshots.map((snapshot) => (
            <div
              key={snapshot.id}
              className={[
                styles.snapshotRow,
                snapshot.id === selectedId ? styles.snapshotRowActive : ''
              ].join(' ')}
            >
              <input
                type="checkbox"
                aria-label={`${t('pages.experiments.history_col_target')} ${snapshot.id}`}
                checked={selection.includes(snapshot.id)}
                onChange={() => toggleSelection(snapshot.id)}
              />
              <button
                type="button"
                className={styles.snapshotSelect}
                aria-pressed={snapshot.id === selectedId}
                onClick={() => {
                  const next = new URLSearchParams(searchParams)
                  next.set('view', 'snapshots')
                  next.set('snapshot', snapshot.id)
                  next.delete('source')
                  setSearchParams(next)
                }}
              >
                <span className={styles.cellStack}>
                  <span>
                    {t(kindKey(snapshot.kind))} · {formatTime(snapshot.createdAt)}
                  </span>
                  <span className={styles.mono}>
                    {snapshot.providerName} · {snapshot.modelId} · {shortSha(snapshot.gitCommit)}
                  </span>
                </span>
              </button>
              <span className={styles.badges}>
                <Badge tone={snapshot.aiStatus === 'confirmed' ? 'success' : 'neutral'}>
                  {snapshot.aiStatus}
                </Badge>
                {snapshot.humanEdited && <Badge tone="warning">{t('pages.experiments.ai_human_edited')}</Badge>}
                {snapshot.warnings > 0 && <Badge tone="warning">{snapshot.warnings}</Badge>}
                <span className={styles.muted}>{snapshot.metricCount}</span>
              </span>
            </div>
          ))}
        </div>
      </Card>

      {detailQuery.isPending && <Skeleton rows={6} />}
      {(detailQuery.isError || (detailQuery.isSuccess && !matches)) && (
        <ErrorState
          title={t('pages.experiments.toast_history_failed')}
          message={detailQuery.error instanceof Error ? detailQuery.error.message : undefined}
          onRetry={() => void detailQuery.refetch()}
          retryLabel={t('pages.experiments.btn_refresh')}
        />
      )}
      {matches && (
        <SnapshotDetailPanel
          detail={detail}
          sourcePath={searchParams.get('source')}
          onOpenReference={onOpenReference}
        />
      )}

      <CompareSnapshotsDialog
        open={compareOpen}
        projectId={projectId}
        leftId={selection[0] ?? null}
        rightId={selection[1] ?? null}
        onClose={() => setCompareOpen(false)}
      />
    </div>
  )
}