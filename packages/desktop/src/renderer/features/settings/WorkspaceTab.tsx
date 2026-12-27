import { useQuery } from '@tanstack/react-query'
import { useNavigate } from 'react-router-dom'

import { useHtmlEnabled, setHtmlEnabled } from '../html/DocumentBody'
import { Banner, Button, Card, ErrorState, Row, Rows, SelectField, Skeleton, SwitchField } from '../../design/components'
import { isThemeMode, THEME_MODES, useThemeStore } from '../../design/theme'
import { useI18n, useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { queryKeys } from '../../lib/query'
import styles from './Settings.module.css'

export function WorkspaceTab(): JSX.Element {
  const t = useT()
  const { language, preference, available, setLanguage } = useI18n()
  const htmlEnabled = useHtmlEnabled()
  const mode = useThemeStore(state => state.mode)
  const setMode = useThemeStore(state => state.setMode)

  return (
    <>
      <Card title={t('pages.settings.appearance')}>
        <div className={styles.fields}>
          <SelectField
            label={t('settings.language.label')}
            value={preference}
            options={[
              { value: 'system', label: t('settings.language.system_hint', { language }) },
              ...available.map(option => ({ value: option.tag, label: option.nativeName }))
            ]}
            onChange={setLanguage}
          />
          <SelectField
            label={t('shell.topbar.theme_label')}
            value={mode}
            options={THEME_MODES.map(value => ({ value, label: t('shell.theme.' + value) }))}
            onChange={value => { if (isThemeMode(value)) setMode(value) }}
          />
          <SwitchField label={t('html.enabled')} checked={htmlEnabled} onChange={setHtmlEnabled} />
        </div>
      </Card>
      <WorkspaceInfo />
    </>
  )
}

function WorkspaceInfo(): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const statusQuery = useQuery({
    queryKey: queryKeys.workspace.status(),
    queryFn: () => ipc.invoke('workspace.status')
  })
  const projectsQuery = useQuery({
    queryKey: queryKeys.projects.list({ includeArchived: true }),
    queryFn: () => ipc.invoke('project.list', { includeArchived: true })
  })

  if (statusQuery.isPending) return <Skeleton rows={3} />
  if (statusQuery.isError) {
    return (
      <ErrorState
        title={t('pages.settings.banner_load_fail')}
        message={statusQuery.error.message}
        retryLabel={t('shell.overview.error_retry')}
        onRetry={() => void statusQuery.refetch()}
      />
    )
  }

  const status = statusQuery.data
  const projects = projectsQuery.data
  const marker = status.markerVersion === null
    ? t('pages.settings.marker_missing')
    : status.schemaVersion === null ? t('pages.settings.marker_damaged') : t('pages.settings.marker_present')

  return (
    <Card
      title={t('pages.settings.tab_workspace')}
      actions={
        <Button size="sm" onClick={() => navigate('/welcome')}>
          {t('pages.settings.btn_change_location')}
        </Button>
      }
    >
      <Rows>
        <Row label={t('pages.settings.row_location')} value={status.root ?? '—'} mono />
        <Row
          label={t('pages.settings.row_projects')}
          value={projects ? t('pages.settings.projects_pair', {
            total: projects.length,
            archived: projects.filter(project => project.status === 'archived').length
          }) : String(status.projectCount)}
        />
      </Rows>
      {status.warnings.map(warning => <Banner key={warning} tone="warning">{warning}</Banner>)}
      <details className={styles.details}>
        <summary>{t('pages.settings.details')}</summary>
        <Rows>
          <Row label={t('pages.settings.row_marker')} value={marker} />
          <Row label={t('pages.settings.row_schema')} value={String(status.schemaVersion ?? '—')} />
        </Rows>
      </details>
    </Card>
  )
}
