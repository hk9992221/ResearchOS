/**
 * Literature browser. Two tabs share the route: project papers (search,
 * filters, per-paper and batch unlink, import, sync, metadata refresh) and the
 * overview editor. Writes are archived-gated; a batch is one call per paper so
 * each outcome is reported separately.
 */

import { lazy, Suspense, useEffect, useMemo, useRef, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate, useSearchParams } from 'react-router-dom'

import { AppError, AppErrorCode, type PaperFileState, type PaperFilters, type ProjectPaper } from '@researchos/shared'

import {
  Banner,
  Button,
  EmptyState,
  ErrorState,
  Page,
  PageHeader,
  SelectField,
  Skeleton,
  Tabs,
  TextInput
} from '../../design/components'
import { useCurrentProject } from '../../app/useCurrentProject'
import { iconFor } from '../../app/icons'
import { useT } from '../../i18n'
import { queryKeys } from '../../lib/query'
import { routeHref } from '../../routes'
import { pushToast } from '../../state/toasts'
import { FolderNavigation, FilePapersDialog, folderTree } from './PaperFolders'
import { FolderImport } from './FolderImport'
import { ProjectPapersTable } from './ProjectPapersTable'
import { UnlinkDialog, type UnlinkOutcome } from './UnlinkDialog'
import { literatureApi } from './api'
import { waitForJob } from './model'
import styles from './literature.module.css'

const OverviewEditor = lazy(() =>
  import('./OverviewEditor').then((module) => ({ default: module.OverviewEditor }))
)
const ImportWizard = lazy(() =>
  import('./ImportWizard').then((module) => ({ default: module.ImportWizard }))
)
const SyncDialog = lazy(() =>
  import('./SyncDialog').then((module) => ({ default: module.SyncDialog }))
)

const PAGE_SIZE = 50
const SEARCH_DEBOUNCE_MS = 250

type Tab = 'list' | 'overview'
type NoteFilter = 'all' | 'with' | 'without'

export default function LiteraturePage({
  projectId
}: {
  readonly projectId?: string
}): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const queryClient = useQueryClient()
  const { projectId: currentProjectId, archived, isLoading: projectLoading } = useCurrentProject()
  const resolvedProjectId = projectId ?? currentProjectId
  const mountedProject = useRef(resolvedProjectId)
  useEffect(() => {
    mountedProject.current = resolvedProjectId
    return () => { mountedProject.current = null }
  }, [resolvedProjectId])

  const [paramsUrl, setParamsUrl] = useSearchParams()
  const value = paramsUrl.get('folder')
  const scope = value === 'unfiled' ? null : value || undefined
  const [filing, setFiling] = useState<string[] | null>(null)
  const [tab, setTab] = useState<Tab>('list')
  const [searchInput, setSearchInput] = useState('')
  const [search, setSearch] = useState('')
  const [fileFilter, setFileFilter] = useState<'all' | PaperFileState>('all')
  const [noteFilter, setNoteFilter] = useState<NoteFilter>('all')
  const [offset, setOffset] = useState(0)
  const [selected, setSelected] = useState<ReadonlyMap<string, ProjectPaper>>(new Map())
  const [exporting, setExporting] = useState(false)
  const [unlinkTargets, setUnlinkTargets] = useState<readonly ProjectPaper[] | null>(null)
  const [importOpen, setImportOpen] = useState(false)
  const [syncOpen, setSyncOpen] = useState(false)
  const [refreshing, setRefreshing] = useState(false)

  useEffect(() => {
    const timer = window.setTimeout(() => setSearch(searchInput), SEARCH_DEBOUNCE_MS)
    return () => window.clearTimeout(timer)
  }, [searchInput])

  useEffect(() => {
    setSelected(new Map())
  }, [search, fileFilter, noteFilter, scope, resolvedProjectId])

  const folders = useQuery({
    queryKey: ['literature', resolvedProjectId ?? 'none', 'folders'],
    queryFn: () => literatureApi.folders(resolvedProjectId as string),
    enabled: resolvedProjectId !== null
  })
  const tree = useMemo(() => folderTree(folders.data ?? []), [folders.data])

  const selectFolder = (id: string | null | undefined) => {
    const next = new URLSearchParams(paramsUrl)
    if (id === undefined) next.delete('folder')
    else next.set('folder', id ?? 'unfiled')
    setParamsUrl(next, { replace: true })
    setOffset(0)
    setSelected(new Map())
  }

  const foldersChanged = (id: string | null | undefined) => {
    if (resolvedProjectId === null) return
    // A running import can finish after navigation. Only refresh its own project's cache then.
    if (mountedProject.current === resolvedProjectId) selectFolder(id)
    void queryClient.invalidateQueries({ queryKey: queryKeys.literature.all(resolvedProjectId) })
  }

  const filters: PaperFilters = {
    ...(scope === undefined ? {} : { folderId: scope }),
    ...(search ? { q: search } : {}),
    ...(fileFilter === 'all' ? {} : { fileState: fileFilter }),
    ...(noteFilter === 'all' ? {} : { hasNote: noteFilter === 'with' })
  }
  const params = { ...filters, limit: PAGE_SIZE, offset }

  const papersQuery = useQuery({
    queryKey: queryKeys.literature.papers(resolvedProjectId ?? 'none', params),
    queryFn: () => literatureApi.papers({ projectId: resolvedProjectId as string, ...params }),
    enabled: resolvedProjectId !== null
  })

  useEffect(() => {
    // A folder can disappear via MCP while this page is open. Wait for both queries
    // so a newly created folder missing only from the old tree stays selected.
    if (scope && folders.isSuccess && !folders.isFetching && !tree.paths.has(scope) &&
        papersQuery.error instanceof AppError && papersQuery.error.code === AppErrorCode.NotFound) {
      selectFolder(undefined)
    }
  }, [scope, folders.isSuccess, folders.isFetching, tree, papersQuery.error])

  useEffect(() => {
    if (papersQuery.data && offset > 0 && papersQuery.data.total <= offset) {
      setOffset(Math.max(0, Math.ceil(papersQuery.data.total / PAGE_SIZE) - 1) * PAGE_SIZE)
    }
  }, [papersQuery.data, offset])

  if (resolvedProjectId === null) {
    return (
      <Page>
        <EmptyState
          title={t('pages.literature.needs_project_title')}
          description={t('pages.literature.needs_project_reason')}
        />
      </Page>
    )
  }

  if (projectLoading && !papersQuery.isSuccess) {
    return (
      <Page>
        <PageHeader title={t('pages.literature.title')} />
        <Skeleton rows={7} />
      </Page>
    )
  }

  const papers = papersQuery.data?.items ?? []
  const total = papersQuery.data?.total ?? 0
  const hasFilters = search !== '' || fileFilter !== 'all' || noteFilter !== 'all'
  const from = total === 0 ? 0 : offset + 1
  const to = Math.min(offset + papers.length, total)
  const selectedPapers = [...selected.values()]
  const exportLabel = t(selected.size ? 'pages.literature.bibtex_selected' : 'pages.literature.bibtex_export',
    { count: selected.size || total })

  const exportBibTeX = async (): Promise<void> => {
    if (exporting) return
    setExporting(true)
    try {
      const result = await literatureApi.bibtex(selected.size
        ? { projectId: resolvedProjectId, paperIds: [...selected.keys()] }
        : { projectId: resolvedProjectId, filters })
      if (result.count === 0) {
        pushToast({ tone: 'warning', title: t('pages.literature.bibtex_empty') })
        return
      }
      const saved = await literatureApi.saveBibTeX(exportLabel, result.content)
      if (!saved.canceled) {
        pushToast({
          tone: 'success',
          title: t('pages.literature.bibtex_saved', { count: result.count }),
          ...(result.incomplete ? { message: t('pages.literature.bibtex_incomplete', { count: result.incomplete }) } : {})
        })
      }
    } catch (cause) {
      pushToast({ tone: 'error', title: t('pages.literature.bibtex_failed'),
        message: cause instanceof Error ? cause.message : String(cause) })
    } finally {
      setExporting(false)
    }
  }

  const openPaper = (paper: ProjectPaper): void => {
    const href = routeHref('paper', { projectId: resolvedProjectId, entityId: paper.id })
    if (href !== undefined) navigate(href)
  }

  const openPdf = (paper: ProjectPaper): void => {
    const href = routeHref('pdf', { projectId: resolvedProjectId, entityId: paper.id })
    if (href !== undefined) navigate(href)
  }

  const refreshMetadata = async (): Promise<void> => {
    setRefreshing(true)
    try {
      const started = await literatureApi.refreshMetadata(resolvedProjectId)
      const job = await waitForJob(started.jobId, literatureApi.job)
      if (job.state === 'succeeded') {
        pushToast({ tone: 'success', title: t('pages.literature.toast_refresh_done') })
        await queryClient.invalidateQueries({ queryKey: queryKeys.literature.all(resolvedProjectId) })
      } else {
        pushToast({
          tone: 'error',
          title: t('pages.literature.toast_refresh_fail'),
          ...(job.error === null ? {} : { message: job.error.message })
        })
      }
    } catch (cause) {
      pushToast({
        tone: 'error',
        title: t('pages.literature.toast_refresh_fail'),
        ...(cause instanceof Error ? { message: cause.message } : {})
      })
    } finally {
      setRefreshing(false)
    }
  }

  const onUnlinkSettled = (outcomes: readonly UnlinkOutcome[]): void => {
    const failed = outcomes.filter((outcome) => !outcome.ok).length
    if (failed === 0) {
      pushToast({ tone: 'success', title: t('pages.literature.toast_deleted', { count: outcomes.length }) })
    } else if (failed === outcomes.length) {
      pushToast({ tone: 'error', title: t('pages.literature.toast_delete_fail') })
    } else {
      pushToast({ tone: 'warning', title: t('pages.literature.toast_delete_partial', { failed }) })
    }
    setSelected(new Map())
    void queryClient.invalidateQueries({ queryKey: queryKeys.literature.all(resolvedProjectId) })
  }

  const headerActions =
    tab === 'list' ? (
      <div className={styles.headerActions}>
        <Button
          variant="secondary"
          disabled={archived || refreshing}
          onClick={() => void refreshMetadata()}
          aria-busy={refreshing}
        >
          {t('pages.literature.btn_refresh_metadata')}
        </Button>
        <Button variant="secondary" disabled={archived} onClick={() => setSyncOpen(true)}>
          {t('pages.literature.btn_sync_check')}
        </Button>
        <FolderImport projectId={resolvedProjectId} folderId={scope ?? undefined}
          disabled={archived} onComplete={(root) => foldersChanged(root ?? scope)} />
        <Button variant="primary" disabled={archived} onClick={() => setImportOpen(true)}>
          {t('pages.literature.btn_import')}
        </Button>
      </div>
    ) : undefined

  return (
    <Page>
      <PageHeader title={t('pages.literature.title')} actions={headerActions} />
      {archived && <Banner tone="warning">{t('pages.literature.archived_banner')}</Banner>}

      <Tabs
        label={t('pages.literature.tab_label')}
        items={[
          { id: 'list', label: t('pages.literature.tab_list') },
          { id: 'overview', label: t('pages.literature.tab_overview') }
        ]}
        value={tab}
        onChange={(id) => setTab(id as Tab)}
      />

      {tab === 'overview' ? (
        <Suspense fallback={<Skeleton rows={10} />}>
          <OverviewEditor projectId={resolvedProjectId} archived={archived} />
        </Suspense>
      ) : (
        <div className={styles.libraryGrid}>
          {folders.isError ? (
            <ErrorState title={t('pages.literature.load_fail')} message={folders.error.message}
              onRetry={() => void folders.refetch()} retryLabel={t('pages.literature.btn_retry')} />
          ) : (
            <FolderNavigation projectId={resolvedProjectId} archived={archived} tree={tree} scope={scope}
              visibleIds={[...new Set([...papers.map((paper) => paper.id), ...selected.keys()])]}
              onSelect={selectFolder} onChanged={foldersChanged} />
          )}
          <div className={styles.tabPanel}>
            <div className={styles.toolbar}>
              <div className={styles.grow}>
                <TextInput
                  label={t('pages.literature.field_search')}
                  hideLabel
                  value={searchInput}
                  placeholder={t('pages.literature.field_search_hint')}
                  onChange={(value) => {
                    setSearchInput(value)
                    setOffset(0)
                  }}
                />
              </div>
              <SelectField
                label={t('pages.literature.filter_file_state')}
                value={fileFilter}
                options={[
                  { value: 'all', label: t('pages.literature.filter_any') },
                  { value: 'ok', label: t('pages.literature.copy_present') },
                  { value: 'missing', label: t('pages.literature.copy_missing') }
                ]}
                onChange={(value) => {
                  setFileFilter(value as 'all' | PaperFileState)
                  setOffset(0)
                }}
              />
              <SelectField
                label={t('pages.literature.filter_note')}
                value={noteFilter}
                options={[
                  { value: 'all', label: t('pages.literature.filter_any') },
                  { value: 'with', label: t('pages.literature.note_present') },
                  { value: 'without', label: t('pages.literature.note_absent') }
                ]}
                onChange={(value) => {
                  setNoteFilter(value as NoteFilter)
                  setOffset(0)
                }}
              />
              <span className={styles.count}>
                {t('pages.literature.pager', { from, to, total })}
              </span>
              <Button variant="secondary" size="sm" aria-busy={exporting}
                disabled={exporting || (!selected.size && !total) || searchInput !== search || papersQuery.isPending}
                onClick={() => void exportBibTeX()}>
                {exportLabel}
              </Button>
            </div>

            {selectedPapers.length > 0 && (
              <div>
                <Button variant="secondary" size="sm" icon={iconFor('folderOpen')} disabled={archived}
                  onClick={() => setFiling(selectedPapers.map((paper) => paper.id))}>
                  {t('pages.literature.file_selected')}
                </Button>
              </div>
            )}
            {papersQuery.isPending ? (
              <Skeleton rows={7} />
            ) : papersQuery.isError ? (
              <ErrorState
                title={t('pages.literature.load_fail')}
                message={papersQuery.error instanceof Error ? papersQuery.error.message : undefined}
                onRetry={() => void papersQuery.refetch()}
                retryLabel={t('pages.literature.btn_retry')}
              />
            ) : papers.length === 0 ? (
              <EmptyState
                title={t(hasFilters ? 'pages.literature.filter_empty_title'
                  : scope !== undefined ? 'pages.literature.folder_empty' : 'pages.literature.project_empty_title')}
                description={!hasFilters && scope !== undefined ? undefined : t(
                  hasFilters ? 'pages.literature.filter_empty_reason' : 'pages.literature.project_empty_reason'
                )}
                action={
                  hasFilters || scope !== undefined ? undefined : (
                    <Button variant="primary" disabled={archived} onClick={() => setImportOpen(true)}>
                      {t('pages.literature.btn_import')}
                    </Button>
                  )
                }
              />
            ) : (
              <>
                <ProjectPapersTable
                  papers={papers}
                  folderPaths={tree.paths}
                  archived={archived}
                  onFile={(id) => setFiling([id])}
                  selected={selected}
                  onToggle={(paper) =>
                    setSelected((current) => {
                      const next = new Map(current)
                      if (next.has(paper.id)) next.delete(paper.id)
                      else next.set(paper.id, paper)
                      return next
                    })
                  }
                  onTogglePage={(checked) =>
                    setSelected((current) => {
                      const next = new Map(current)
                      for (const paper of papers) {
                        if (checked) next.set(paper.id, paper)
                        else next.delete(paper.id)
                      }
                      return next
                    })
                  }
                  onOpenPaper={openPaper}
                  onOpenPdf={openPdf}
                  onUnlink={(paper) => setUnlinkTargets([paper])}
                />
                <div className={styles.batchRow}>
                  <Button
                    variant="danger"
                    size="sm"
                    disabled={archived || selectedPapers.length === 0}
                    onClick={() => setUnlinkTargets(selectedPapers)}
                  >
                    {t('pages.literature.btn_delete_selected', { count: selectedPapers.length })}
                  </Button>
                  <Button
                    variant="ghost"
                    size="sm"
                    disabled={selected.size === 0}
                    onClick={() => setSelected(new Map())}
                  >
                    {t('pages.literature.btn_clear_selection')}
                  </Button>
                  <span className={styles.subtle}>
                    {t('pages.literature.project_count', { count: total })}
                  </span>
                  <div className={styles.grow} />
                  <div className={styles.footerRow}>
                    <Button
                      variant="secondary"
                      size="sm"
                      disabled={offset === 0}
                      onClick={() => setOffset(Math.max(0, offset - PAGE_SIZE))}
                    >
                      {t('pages.literature.btn_prev')}
                    </Button>
                    <Button
                      variant="secondary"
                      size="sm"
                      disabled={offset + PAGE_SIZE >= total}
                      onClick={() => setOffset(offset + PAGE_SIZE)}
                    >
                      {t('pages.literature.btn_next')}
                    </Button>
                  </div>
                </div>
              </>
            )}
          </div>
        </div>
      )}

      {filing && <FilePapersDialog projectId={resolvedProjectId} tree={tree} scope={scope} archived={archived}
        paperIds={filing} onChanged={foldersChanged} onClose={() => setFiling(null)} />}

      {importOpen && (
        <Suspense fallback={null}>
          <ImportWizard
            open
            projectId={resolvedProjectId}
            folderId={scope ?? undefined}
            onClose={() => setImportOpen(false)}
            onImported={(root) => foldersChanged(root ?? scope)}
          />
        </Suspense>
      )}

      {syncOpen && (
        <Suspense fallback={null}>
          <SyncDialog
            open
            projectId={resolvedProjectId}
            onClose={() => setSyncOpen(false)}
            onApplied={() => {
              void queryClient.invalidateQueries({
                queryKey: queryKeys.literature.all(resolvedProjectId)
              })
            }}
          />
        </Suspense>
      )}

      <UnlinkDialog
        open={unlinkTargets !== null}
        projectId={resolvedProjectId}
        papers={unlinkTargets ?? []}
        onClose={() => setUnlinkTargets(null)}
        onSettled={onUnlinkSettled}
      />
    </Page>
  )
}