import { useMemo, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link } from 'react-router-dom'

import type {
  ComparisonMatrix,
  ExperimentView,
  MetricSet,
  RunParams,
  RunSummary,
  SnapshotDetail,
  TargetRef
} from '@researchos/shared'

import { Badge, Button, Card, ErrorState, Row, Rows, Skeleton, Table } from '../../design/components'
import { useT } from '../../i18n'
import { experimentsApi } from './api'
import { formatTime, runHref, shortSha, snapshotHref, type SourceHref } from './model'
import { RunStatusBadge } from './StatusBadge'
import styles from './experiments.module.css'

const METRIC_BATCH = 50

/** Keep the captured values separate from the run's editable parameters. */
export function CapturedParams({ params, sourceHref }: {
  readonly params?: RunParams
  readonly sourceHref?: SourceHref
}): JSX.Element | null {
  const t = useT()
  const entries = Object.entries(params ?? {}).sort(([a], [b]) => a.localeCompare(b))
  if (entries.length === 0) return null
  return (
    <Rows>
      <Row
        label={t('pages.experiments.captured_params')}
        value={
          <span className={styles.runParams}>
            {entries.map(([key, param]) => {
              const source = param.source
              const href = source ? sourceHref?.(source) : undefined
              const title = source?.pointer ? `${source.path}#${source.pointer}` : source?.path
              const text = `${key}=${param.value}`
              return href === undefined ? (
                <span key={key} title={title}>{text}</span>
              ) : (
                <Link key={key} className={styles.crumbLink} title={title} to={href}>{text}</Link>
              )
            })}
          </span>
        }
      />
    </Rows>
  )
}

export function MetricTable({ data, sourceHref }: {
  readonly data: MetricSet
  readonly sourceHref?: SourceHref
}): JSX.Element {
  const t = useT()
  const [limit, setLimit] = useState(METRIC_BATCH)
  const fileCount = useMemo(
    () => new Set(data.metrics.map((metric) => metric.source.path).filter(Boolean)).size,
    [data.metrics]
  )
  return (
    <div className={styles.metricList}>
      {data.metrics.length > 0 && (
        <span className={styles.muted}>
          {t('pages.experiments.metric_summary', { count: data.metrics.length, files: fileCount })}
        </span>
      )}
      <Table
        label={t('pages.experiments.metrics_title')}
        columns={[
          t('pages.experiments.metric_key'),
          t('pages.experiments.metric_value'),
          t('pages.experiments.metric_source')
        ]}
        empty={<span className={styles.muted}>{t('pages.experiments.metrics_empty_title')}</span>}
      >
        {data.metrics.slice(0, limit).map((metric, index) => {
          const { path, line, pointer, sha256 } = metric.source
          const href = sourceHref?.(metric.source)
          const locator = path + (line === null ? '' : `:${line}`) + (pointer ? `#${pointer}` : '')
          const raw = metric.raw || (Number.isFinite(metric.value) ? String(metric.value) : '')
          return (
            <tr key={`${locator}-${metric.key}-${index}`}>
              <td>
                {metric.key || metric.label}
                {metric.context && <div className={styles.muted}>{JSON.stringify(metric.context)}</div>}
              </td>
              <td className={styles.mono}>
                {raw || '—'}{raw && metric.unit && !raw.endsWith(metric.unit) ? ` ${metric.unit}` : ''}
              </td>
              <td className={styles.mono} title={sha256 ? `SHA-256 ${sha256}` : undefined}>
                {href === undefined ? (locator || '—') : (
                  <Link className={styles.crumbLink} to={href}>{locator}</Link>
                )}
              </td>
            </tr>
          )
        })}
      </Table>
      {limit < data.metrics.length && (
        <Button variant="ghost" size="sm" onClick={() => setLimit(limit + METRIC_BATCH)}>
          {t('pages.experiments.metric_more', { count: Math.min(METRIC_BATCH, data.metrics.length - limit) })}
        </Button>
      )}
      {data.unparsed.map(({ path, reason }, index) => (
        <p className={styles.reason} key={`${path}-${index}`}>
          {t('pages.experiments.metric_unparsed', { path, reason })}
        </p>
      ))}
    </div>
  )
}

interface ResultSummaryProps {
  readonly projectId: string
  readonly target: TargetRef
  readonly experiment: ExperimentView
  readonly run?: RunSummary
  /** null means there are no recorded results for this target. */
  readonly snapshot: SnapshotDetail | null
  readonly sourceHref: SourceHref
}

/** A historical result must never pick up data from the current working tree. */
export function ResultSummary({
  projectId, target, experiment, run, snapshot, sourceHref
}: ResultSummaryProps): JSX.Element | null {
  const t = useT()
  const dir = run?.dirRef ?? experiment.dirRef
  const live = snapshot === null && dir !== null
  const metricsQuery = useQuery({
    queryKey: ['experiments', projectId, 'metrics', target.kind, target.id, dir, experiment.scanRules],
    queryFn: () => experimentsApi.metrics(projectId, target),
    enabled: live
  })
  const gitQuery = useQuery({
    queryKey: ['experiments', projectId, 'git', target.kind, target.id, dir],
    queryFn: () => experimentsApi.gitInfo(projectId, target),
    enabled: live
  })
  if (snapshot === null && !live) return null

  const metrics = snapshot === null ? metricsQuery.data : snapshot.metrics
  const git = snapshot === null ? gitQuery.data : snapshot.gitInfo
  const refresh = (): void => {
    void metricsQuery.refetch()
    void gitQuery.refetch()
  }

  return (
    <Card
      title={t('pages.experiments.result_summary')}
      actions={live && (
        <Button
          size="sm"
          variant="ghost"
          disabled={metricsQuery.isFetching || gitQuery.isFetching}
          onClick={refresh}
        >
          {t('pages.experiments.btn_refresh')}
        </Button>
      )}
    >
      <div className={styles.badges}>
        {snapshot === null ? (
          <>
            <Badge tone="neutral">{t('pages.experiments.current_directory')}</Badge>
            <span className={styles.mono}>{dir}</span>
          </>
        ) : (
          <>
            <Link className={styles.crumbLink} to={snapshotHref(snapshot, experiment.id)}>
              {t('pages.experiments.history_meta_id', { id: snapshot.id })}
            </Link>
            <span className={styles.muted}>{formatTime(snapshot.createdAt)}</span>
          </>
        )}
        {git?.detected && (
          <>
            <details className={styles.mono}>
              <summary title={git.commit ?? undefined}>
                {t('pages.experiments.history_meta_git', {
                  branch: git.branch ?? (git.available ? t('pages.experiments.git_detached') : '—'),
                  commit: git.commitShort || shortSha(git.commit)
                })}
              </summary>
              {git.commit && <div>{git.commit}</div>}
              <div>{t('pages.experiments.git_captured')} · {formatTime(git.capturedAt)}</div>
            </details>
            {git.dirty && <Badge tone="warning">{t('pages.experiments.git_dirty')}</Badge>}
          </>
        )}
      </div>
      <CapturedParams params={snapshot?.aiAnalysis?.config.runParams} sourceHref={sourceHref} />
      {live && metricsQuery.isPending && <Skeleton rows={2} />}
      {live && metricsQuery.isError ? (
        <ErrorState
          title={t('pages.experiments.banner_scan_failed')}
          message={metricsQuery.error.message}
          onRetry={refresh}
          retryLabel={t('pages.experiments.btn_refresh')}
        />
      ) : metrics !== undefined && (
        <MetricTable key={snapshot?.id ?? dir} data={metrics} sourceHref={sourceHref} />
      )}
    </Card>
  )
}

/** Prefer the recorded matrix. Otherwise label the latest saved results explicitly. */
export function RunResults({ projectId, experimentId, captured, runs }: {
  readonly projectId: string
  readonly experimentId: string
  readonly captured?: ComparisonMatrix | null
  readonly runs: readonly RunSummary[]
}): JSX.Element | null {
  const t = useT()
  const query = useQuery({
    queryKey: ['experiments', projectId, 'matrix', experimentId, 'summary'],
    queryFn: () => experimentsApi.compare({ projectId, experimentId, diffParams: true }),
    enabled: !captured && runs.length > 0
  })
  if (!captured && runs.length === 0) return null
  if (!captured && query.isError) {
    return (
      <ErrorState
        title={t('pages.experiments.matrix_failed')}
        message={query.error.message}
        onRetry={() => void query.refetch()}
        retryLabel={t('pages.experiments.btn_refresh')}
      />
    )
  }
  const matrix = captured ?? query.data
  if (matrix === undefined) return <Skeleton rows={2} />
  if (matrix.runs.length === 0) return null
  const active = new Set(runs.map(({ id }) => id))
  return (
    <Card title={t(captured ? 'pages.experiments.captured_results' : 'pages.experiments.run_results')}>
      <div className={styles.metricList}>
        {matrix.runs.map((run) => {
          const href = active.has(run.runId) ? runHref(projectId, experimentId, run.runId) : undefined
          const rows = matrix.metricRows.filter((row) => Number.isFinite(row.values[run.runId]))
          return (
            <div key={run.runId} className={styles.rowBetween}>
              <div className={styles.badges}>
                {href === undefined ? run.label : (
                  <Link className={styles.crumbLink} to={href}>{run.label}</Link>
                )}
                <RunStatusBadge status={run.status} />
              </div>
              <div className={styles.runParams}>
                {rows.length === 0 && t('pages.experiments.results_run_empty')}
                {rows.map((row) => (
                  <span key={`${row.key}-${JSON.stringify(row.context)}`}>
                    {row.key}{row.context && ` ${JSON.stringify(row.context)}`}={row.values[run.runId]}
                  </span>
                ))}
              </div>
            </div>
          )
        })}
      </div>
    </Card>
  )
}
