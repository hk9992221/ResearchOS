import { useEffect, useMemo, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { useNavigate, useSearchParams } from 'react-router-dom'

import type { TargetRef } from '@researchos/shared'

import {
  Badge,
  Banner,
  Button,
  Card,
  EmptyState,
  ErrorState,
  Page,
  PageHeader,
  Rows,
  Row,
  Skeleton,
  Tabs
} from '../../design/components'
import { rememberWork, useWorkspaceRoot } from '../../lib/work-resume'
import { useCurrentProject } from '../../app/useCurrentProject'
import { Toasts } from '../../app/Toasts'
import { useT } from '../../i18n'
import { queryKeys } from '../../lib/query'
import { routeHref } from '../../routes'
import { experimentsApi } from './api'
import { AnalysisTab } from './AnalysisTab'
import { RunDialog } from './RunDialog'
import { RunStatusBadge } from './StatusBadge'
import { SnapshotsTab } from './SnapshotsTab'
import { formatTime, parseRosTarget, rosHrefFor, runHref } from './model'
import { useFeatureToasts } from './useFeatureToasts'
import styles from './experiments.module.css'

export interface RunDetailPageProps {
  readonly projectId?: string
  readonly entityId?: string
}

/** Project-wide references may point straight to a run without its parent id. */
export default function RunDetailPage({ projectId, entityId }: RunDetailPageProps): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const { projectId: currentProjectId, archived } = useCurrentProject()
  const resolvedProjectId = projectId ?? currentProjectId
  const [searchParams, setSearchParams] = useSearchParams()
  const parentHint = searchParams.get('experiment')
  const tab = searchParams.get('view') === 'snapshots' ? 'snapshots' : 'results'
  const [dialog, setDialog] = useState<'edit' | 'reuse' | null>(null)
  const { toasts, notify, dismiss } = useFeatureToasts()

  const runQuery = useQuery({
    queryKey: ['experiments', resolvedProjectId, 'run', entityId],
    queryFn: () => experimentsApi.run(resolvedProjectId as string, entityId as string),
    enabled: resolvedProjectId !== null && entityId !== undefined && !parentHint
  })
  const experimentId = parentHint || runQuery.data?.experimentId || null

  const detailQuery = useQuery({
    queryKey: queryKeys.experiments.detail(resolvedProjectId ?? 'none', experimentId ?? 'none'),
    queryFn: () => experimentsApi.get(resolvedProjectId as string, experimentId as string),
    enabled: resolvedProjectId !== null && experimentId !== null
  })

  const run = useMemo(
    () => detailQuery.data?.runs.find((candidate) => candidate.id === entityId) ?? null,
    [detailQuery.data, entityId]
  )

  const root=useWorkspaceRoot()
  useEffect(()=>{
    if(root&&resolvedProjectId&&run&&!run.deletedAt)rememberWork(root,{kind:'run',projectId:resolvedProjectId,entityId:run.id,title:run.displayName||run.title,experimentId:experimentId??undefined})
  },[root,resolvedProjectId,run?.id,experimentId])
  const target = useMemo<TargetRef>(() => ({ kind: 'run', id: entityId ?? '' }), [entityId])

  const openExperiment = (): void => {
    if (resolvedProjectId === null || experimentId === null) return
    const href = routeHref('experiment', {
      projectId: resolvedProjectId,
      entityId: experimentId
    })
    if (href !== undefined) navigate(href)
  }

  const openReference = (href: string): void => {
    if (resolvedProjectId === null) return
    const parsed = parseRosTarget(href)
    if (parsed === null) return
    const route = rosHrefFor(parsed, resolvedProjectId)
    if (route !== null) navigate(route)
  }

  if (resolvedProjectId === null) {
    return (
      <Page>
        <EmptyState
          title={t('pages.experiments.needs_project_title')}
          description={t('pages.experiments.needs_project_reason')}
        />
      </Page>
    )
  }

  if (entityId === undefined) {
    return (
      <Page>
        <EmptyState
          title={t('pages.experiments.notfound_title')}
          description={t('pages.experiments.notfound_reason')}
        />
      </Page>
    )
  }

  if (experimentId === null && runQuery.isError) {
    return (
      <Page>
        <ErrorState
          title={t('pages.experiments.notfound_title')}
          message={runQuery.error.message}
          onRetry={() => void runQuery.refetch()}
          retryLabel={t('pages.experiments.btn_refresh')}
        />
      </Page>
    )
  }

  if (detailQuery.isPending) {
    return (
      <Page>
        <PageHeader title={t('pages.experiments.detail_title')} />
        <Skeleton rows={8} />
      </Page>
    )
  }

  if (detailQuery.isError || run === null || detailQuery.data === undefined) {
    return (
      <Page>
        <PageHeader title={t('pages.experiments.detail_title')} />
        <ErrorState
          title={t('pages.experiments.notfound_title')}
          message={
            detailQuery.error instanceof Error ? detailQuery.error.message : undefined
          }
          onRetry={() => void detailQuery.refetch()}
          retryLabel={t('pages.experiments.btn_refresh')}
        />
      </Page>
    )
  }

  const detail = detailQuery.data
  const experiment = detail.experiment
  const paramEntries = Object.entries(run.params).sort(([left], [right]) =>
    left.localeCompare(right)
  )

  return (
    <Page>
      <div className={styles.detailHeader}>
        <PageHeader
          title={run.displayName || run.title || t('pages.experiments.run_unnamed')}
          description={t('pages.experiments.run_banner_message')}
          actions={
            <div className={styles.actions}>
              <Button variant="secondary" onClick={openExperiment}>
                {t('pages.experiments.btn_back')}
              </Button>
              {run.paramCount > 0 && (
                <Button
                  variant="secondary"
                  onClick={() => setDialog('reuse')}
                  disabled={archived}
                  title={archived ? t('pages.experiments.readonly_tooltip') : undefined}
                >
                  {t('pages.experiments.btn_reuse_params')}
                </Button>
              )}
              <Button
                variant="primary"
                onClick={() => setDialog('edit')}
                disabled={archived}
                title={archived ? t('pages.experiments.readonly_tooltip') : undefined}
              >
                {t('pages.experiments.btn_edit')}
              </Button>
            </div>
          }
        />
        <div className={styles.breadcrumbs}>
          <button type="button" className={styles.crumbLink} onClick={openExperiment}>
            {experiment.title}
          </button>
          <span aria-hidden="true">/</span>
          <span>{run.displayName || run.title}</span>
        </div>
      </div>

      {archived && (
        <Banner tone="warning" title={t('pages.experiments.readonly_title')}>
          {t('pages.experiments.readonly_message')}
        </Banner>
      )}

      <Card title={t('pages.experiments.results_card_title')}>
        <div className={styles.stack}>
          <div className={styles.badges}>
            <RunStatusBadge status={run.status} />
            <Badge tone="neutral">{run.paramCount}</Badge>
            <span className={styles.muted}>
              {t('pages.experiments.col_analyzed')}: {formatTime(run.lastAnalyzedAt)}
            </span>
          </div>
          <Rows>
            <Row
              label={t('pages.experiments.run_dir_label')}
              value={run.dirRef ?? t('pages.experiments.run_dir_inherit')}
              mono={run.dirRef !== null}
            />
            {paramEntries.length === 0 ? (
              <Row
                label={t('pages.experiments.run_params_label')}
                value={t('pages.experiments.params_none')}
              />
            ) : (
              paramEntries.map(([key, value]) => (
                <Row key={key} label={key} value={value.value} mono />
              ))
            )}
          </Rows>
        </div>
      </Card>

      <Tabs
        label={t('pages.experiments.run_banner_title', { name: run.displayName || run.title })}
        items={[
          { id: 'results', label: t('pages.experiments.tab_results') },
          { id: 'snapshots', label: t('pages.experiments.tab_history') }
        ]}
        value={tab}
        onChange={(view) => setSearchParams({ experiment: experiment.id, view })}
      />

      {tab === 'results' && (
        <AnalysisTab
          projectId={resolvedProjectId}
          target={target}
          mode="results"
          experiment={experiment}
          run={run}
          archived={archived}
          onOpenReference={openReference}
          notify={notify}
        />
      )}

      {tab === 'snapshots' && (
        <SnapshotsTab projectId={resolvedProjectId} target={target} onOpenReference={openReference} />
      )}

      <RunDialog
        open={dialog !== null}
        projectId={resolvedProjectId}
        experimentId={experiment.id}
        experimentDirRef={experiment.dirRef}
        run={dialog === 'edit' ? run : null}
        initialParams={dialog === 'reuse' ? run.params : undefined}
        onClose={() => setDialog(null)}
        onSaved={(savedId) => {
          setDialog(null)
          if (dialog !== 'reuse') return
          const href = runHref(resolvedProjectId, experiment.id, savedId)
          if (href !== undefined) navigate(href)
        }}
        notify={notify}
      />

      <Toasts toasts={toasts} onDismiss={dismiss} />
    </Page>
  )
}