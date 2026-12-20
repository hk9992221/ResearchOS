import { BackupPanel } from './BackupPanel'
import { useQuery } from '@tanstack/react-query'
import { useNavigate } from 'react-router-dom'

import { Banner, Button, Card, ErrorState, Row, Rows, Skeleton } from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { queryKeys } from '../../lib/query'
import { routeHref } from '../../routes'
import { useShellStore } from '../../state/shell'
import { formatBytes } from '../../lib/bytes'
import styles from './Settings.module.css'

/** Storage section: workspace footprint and the maintenance destinations. */
function SpaceUsage(): JSX.Element {
  const t = useT()

  const scanQuery = useQuery({
    queryKey: ['workspace', 'scan'],
    queryFn: () => ipc.invoke('workspace.scan', {})
  })

  if (scanQuery.isPending) return <Skeleton rows={3} />
  if (scanQuery.data === undefined) {
    return (
      <ErrorState
        title={t('pages.settings.workspace_size_missing')}
        message={scanQuery.error?.message ?? t('pages.common.status_unavailable')}
        retryLabel={t('shell.overview.error_retry')}
        onRetry={() => void scanQuery.refetch()}
      />
    )
  }

  const scan = scanQuery.data
  return (
    <Card
      title={t('pages.settings.space')}
      actions={
        <Button size="sm" disabled={scanQuery.isFetching} onClick={() => void scanQuery.refetch()}>
          {t('shell.overview.btn_refresh')}
        </Button>
      }
    >
      <Rows>
        <Row label={t('pages.settings.row_workspace_size')} value={formatBytes(scan.totalBytes, t)} />
        <Row label={t('pages.settings.row_database')} value={formatBytes(scan.dbBytes, t)} />
        <Row label={t('pages.settings.row_library')} value={formatBytes(scan.libraryBytes, t)} />
        <Row
          label={t('pages.settings.row_free_space')}
          value={scan.freeBytes === null ? t('pages.common.status_unavailable') : formatBytes(scan.freeBytes, t)}
        />
        <Row label={t('pages.settings.row_location')} value={scan.root} mono />
      </Rows>
      {scanQuery.isRefetchError && <Banner tone="warning">{scanQuery.error.message}</Banner>}
    </Card>
  )
}

export function StorageTab(): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const projectId = useShellStore(state => state.currentProjectId)
  const trashHref = projectId === null ? undefined : routeHref('trash', { projectId })
  const consistencyHref = projectId === null ? undefined : routeHref('consistency', { projectId })

  return (
    <>
      <SpaceUsage />
      <BackupPanel />
      <Card title={t('pages.settings.maintenance')}>
        <div className={styles.actions}>
          <Button
            variant="secondary"
            size="sm"
            disabled={trashHref === undefined}
            onClick={() => trashHref !== undefined && navigate(trashHref)}
          >
            {t('pages.settings.btn_recycle_bin')}
          </Button>
          <Button
            variant="secondary"
            size="sm"
            disabled={consistencyHref === undefined}
            onClick={() => consistencyHref !== undefined && navigate(consistencyHref)}
          >
            {t('pages.settings.btn_file_consistency')}
          </Button>
          <Button
            variant="secondary"
            size="sm"
            onClick={() => navigate(routeHref('diagnostics') ?? '/diagnostics')}
          >
            {t('pages.settings.btn_diagnostics')}
          </Button>
        </div>
      </Card>
    </>
  )
}
