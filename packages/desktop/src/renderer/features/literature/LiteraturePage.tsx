/**
 * Literature browser. Three tabs share the route: project papers (search,
 * filters, unlink, import, sync and metadata refresh), the comparison matrix
 * and the overview editor. The list and matrix share filters.
 */

import { lazy, Suspense, useEffect, useMemo, useRef, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate, useSearchParams } from 'react-router-dom'

import {
  AppError, AppErrorCode, type LibraryOrganization, type PaperFilters, type ProjectPaper
} from '@researchos/shared'

import { WritingDialog } from '../writing/WritingDialog'
import { Banner, Button, EmptyState, ErrorState, Menu, Page, PageHeader, Skeleton, Tabs } from '../../design/components'
import { useCurrentProject } from '../../app/useCurrentProject'
import { iconFor } from '../../app/icons'
import { useT } from '../../i18n'
import { queryKeys } from '../../lib/query'
import { routeHref } from '../../routes'
import { pushToast } from '../../state/toasts'
import { FolderNavigation, FilePapersDialog, folderTree } from './PaperFolders'
import { FolderImport } from './FolderImport'
import { LibraryTools } from './LibraryTools'
import { OrganizePapersDialog, UnmergeDialog } from './Organization'
import {
  FilterBar, SmartFolderDialog, SmartFolders, paperFilters, validYear, type FilterInput
} from './OrganizationFilters'
import { ProjectPapersTable } from './ProjectPapersTable'
import { UnlinkDialog, type UnlinkOutcome } from './UnlinkDialog'
import { literatureApi } from './api'
import { collectPapers, paperDisplay, waitForJob } from './model'
import { BatchReading, ReadingJobs } from '../paper/BatchReading'
import styles from './literature.module.css'

const Matrix = lazy(() => import('./matrix/Matrix'))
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

type Tab = 'list' | 'matrix' | 'overview'
type LibraryDialog =
  | { kind: 'edit'; papers: readonly ProjectPaper[] }
  | { kind: 'unmerge'; paper: ProjectPaper }
  | { kind: 'smart'; folder?: LibraryOrganization['smartFolders'][number] }

export default function LiteraturePage({
  projectId
}: {
  readonly projectId?: string
}): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const queryClient = useQueryClient()
  const { projectId: currentProjectId, project, isLoading: projectLoading, error: projectError } = useCurrentProject()
  const resolvedProjectId = projectId ?? currentProjectId
  const archived = project?.status === 'archived'
  const readOnly = archived || !project || !!projectError || project.id !== resolvedProjectId
  const mountedProject = useRef(resolvedProjectId)
  useEffect(() => {
    mountedProject.current = resolvedProjectId
    return () => { mountedProject.current = null }
  }, [resolvedProjectId])

  const [paramsUrl, setParamsUrl] = useSearchParams()
  const value = paramsUrl.get('folder')
  const scope = value === 'unfiled' ? null : value || undefined
  const [filing, setFiling] = useState<string[] | null>(null)
  const view = paramsUrl.get('view')
  const tab: Tab = view === 'overview' || view === 'matrix' ? view : 'list'
  const setTab = (id: Tab) => {
    const next = new URLSearchParams(paramsUrl)
    if (id === 'list') next.delete('view')
    else next.set('view', id)
    setParamsUrl(next, { replace: true })
  }
  const [writing, setWriting] = useState(false)
  const [dialog, setDialog] = useState<LibraryDialog | null>(null)
  const [draft, setDraft] = useState<FilterInput>({})
  const [applied, setApplied] = useState(draft)
  const filtering = draft !== applied
  const [offset, setOffset] = useState(0)
  const [selected, setSelected] = useState<ReadonlyMap<string, ProjectPaper>>(new Map())
  const [selecting, setSelecting] = useState(false)
  const selectionRun = useRef(0)
  useEffect(() => {
    setSelecting(false)
    setUnlinkTargets(null)
    return () => { selectionRun.current++ }
  }, [resolvedProjectId, scope, draft, tab])
  const [matrixResults, setMatrixResults] = useState<string[] | null>(null)
  const [exporting, setExporting] = useState(false)
  const [unlinkTargets, setUnlinkTargets] = useState<readonly ProjectPaper[] | null>(null)
  const [importOpen, setImportOpen] = useState(false)
  const [syncOpen, setSyncOpen] = useState(false)
  const [refreshing, setRefreshing] = useState(false)

  const applyFilters = (next: FilterInput) => {
    setApplied(next)
    setMatrixResults(null)
    setOffset(0)
    setSelected(new Map())
  }
  const changeFilters = (next: FilterInput, debounce = false) => {
    setDraft(next)
    if (!debounce && validYear(next.year)) applyFilters(next)
  }
  useEffect(() => {
    if (!filtering || !validYear(draft.year)) return
    const timer = window.setTimeout(() => applyFilters(draft), SEARCH_DEBOUNCE_MS)
    return () => window.clearTimeout(timer)
  }, [draft, filtering])

  useEffect(() => {
    setSelected(new Map())
    setMatrixResults(null)
    setOffset(0)
  }, [scope, resolvedProjectId])

  const organization = useQuery({
    queryKey: ['literature', resolvedProjectId ?? 'none', 'organization'],
    queryFn: () => literatureApi.organization(resolvedProjectId as string),
    enabled: resolvedProjectId !== null
  })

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

  const applySmart = ({ folderId, year, ...rest }: PaperFilters) => {
    selectFolder(folderId)
    changeFilters({ ...rest, ...(year ? { year: String(year) } : {}) })
  }
  const filters = paperFilters(applied, scope)
  const params = { ...filters, limit: PAGE_SIZE, offset }

  const pin = useMutation({
    mutationFn: ({ project, paper }: { project: string; paper: ProjectPaper }) =>
      literatureApi.pin(project, paper.id, !paper.pinned),
    onSuccess: async ({ pinned }, { project }) => {
      if (pinned && mountedProject.current === project) setOffset(0)
      await queryClient.invalidateQueries({ queryKey: queryKeys.literature.all(project) })
    },
    onError: cause => pushToast({
      tone: 'error', title: t('pages.literature.pin_failed'), message: cause.message
    })
  })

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
  const hasFilters = Object.keys(filters).some((key) => key !== 'folderId')
  const tags = organization.data?.tags ?? []
  const canEdit = !readOnly && organization.isSuccess && !filtering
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

  const libraryChanged = () => {
    setSelected(new Map())
    void queryClient.invalidateQueries({ queryKey: queryKeys.literature.all(resolvedProjectId) })
  }
  const dialogProps = {
    projectId: resolvedProjectId,
    archived: readOnly,
    onChanged: libraryChanged,
    onClose: () => setDialog(null)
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
    setSelected(new Map(outcomes.filter(item => !item.ok).map(({paper}) => [paper.id,paper])))
    void queryClient.invalidateQueries({queryKey:queryKeys.literature.all(resolvedProjectId)})
  }

  const allOnPage = !!papers.length && papers.every(row=>selected.has(row.id))
  const locked = pin.isPending || selecting || filtering || !papersQuery.isSuccess
  function togglePage(checked: boolean) {
    if (locked) return
    setSelected(current => {
      const next = new Map(current)
      for (const paper of papers) {
        if (checked) next.set(paper.id,paper)
        else next.delete(paper.id)
      }
      return next
    })
  }
  async function selectAll() {
    if (locked || !resolvedProjectId) return
    const token = ++selectionRun.current
    setSelecting(true)
    try {
      const all = await collectPapers(total, offset=>literatureApi.papers({
        projectId:resolvedProjectId,...filters,offset,limit:200
      }),()=>token===selectionRun.current)
      if (token===selectionRun.current) setSelected(all)
    } catch {
      if (token===selectionRun.current) {
        pushToast({tone:'warning',title:t('pages.literature.selection_changed')})
        void papersQuery.refetch()
      }
    } finally { if (token===selectionRun.current) setSelecting(false) }
  }
  const headerActions =
    tab === 'list' ? (
      <div className={styles.headerActions}>
        <Button variant="secondary" onClick={() => setWriting(true)}>{t('writing.title')}</Button>
        <FolderImport projectId={resolvedProjectId} folderId={scope ?? undefined}
          disabled={readOnly} onComplete={(root) => foldersChanged(root ?? scope)} />
        <Button variant="primary" disabled={readOnly} onClick={() => setImportOpen(true)}>
          {t('pages.literature.btn_import')}
        </Button>
        <Menu label={t('pages.literature.maintenance')} items={[
          {id:'sync',label:t('pages.literature.btn_sync_check'),disabled:readOnly,onSelect:()=>setSyncOpen(true)},
          {id:'refresh',label:t('pages.literature.btn_refresh_metadata'),disabled:readOnly || refreshing,
            onSelect:()=>void refreshMetadata()}
        ]}/>
      </div>
    ) : <Button variant="secondary" onClick={() => setWriting(true)}>{t('writing.title')}</Button>

  return (
    <Page>
      <PageHeader title={t('pages.literature.title')} actions={headerActions} />
      {writing && <WritingDialog projectId={resolvedProjectId} initialSources={selectedPapers.map((paper) => ({kind:'paper',id:paper.id,version:paper.updatedAt}))} onClose={() => setWriting(false)} />}
      {archived && <Banner tone="warning">{t('pages.literature.archived_banner')}</Banner>}
      {projectError && <Banner tone="danger">{projectError.message}</Banner>}

      <Tabs
        label={t('pages.literature.tab_label')}
        items={[
          { id: 'list', label: t('pages.literature.tab_list') },
          { id: 'matrix', label: t('matrix.tab') },
          { id: 'overview', label: t('pages.literature.tab_overview') }
        ]}
        value={tab}
        onChange={(id) => setTab(id as Tab)}
      />

      {tab === 'matrix' ? (
        <Suspense fallback={<Skeleton rows={7} />}>
          <Matrix projectId={resolvedProjectId} filters={filters} selectedIds={[...selected.keys()]} readOnly={readOnly}
            onOverview={ids => { setMatrixResults(ids); setTab('overview') }} />
        </Suspense>
      ) : tab === 'overview' ? (
        <Suspense fallback={<Skeleton rows={10} />}>
          <OverviewEditor projectId={resolvedProjectId} archived={readOnly} selected={[...selected.keys()]}
            filters={filters} current={matrixResults} />
        </Suspense>
      ) : (
        <div className={styles.libraryGrid}>
          <aside className={styles.folders}>
            {folders.isError ? (
              <ErrorState title={t('pages.literature.load_fail')} message={folders.error.message}
                onRetry={() => void folders.refetch()} retryLabel={t('pages.literature.btn_retry')} />
            ) : (
              <FolderNavigation projectId={resolvedProjectId} archived={readOnly} tree={tree} scope={scope}
                visibleIds={[...new Set([...papers.map((paper) => paper.id), ...selected.keys()])]}
                onSelect={selectFolder} onChanged={foldersChanged} />
            )}
            <SmartFolders folders={organization.data?.smartFolders ?? []} filters={filters}
              archived={readOnly} onApply={applySmart} onDelete={(folder) => setDialog({ kind: 'smart', folder })} />
          </aside>
          <div className={styles.tabPanel}>
            {organization.isError && (
              <Banner tone="danger" title={t('pages.literature.organization_error')}
                action={<Button size="sm" onClick={() => void organization.refetch()}>{t('pages.literature.btn_retry')}</Button>}>
                {organization.error.message}
              </Banner>
            )}
            <FilterBar draft={draft} tags={tags} canSave={canEdit && hasFilters} onSave={() => setDialog({ kind: 'smart' })}
              onChange={changeFilters}>
              <span className={styles.count}>
                {t('pages.literature.pager', { from, to, total })}
              </span>
              <Button variant="secondary" size="sm" aria-busy={exporting}
                disabled={exporting || (!selected.size && !total) || filtering || !papersQuery.isSuccess}
                onClick={() => void exportBibTeX()}>
                {exportLabel}
              </Button>
              <LibraryTools projectId={resolvedProjectId} folderId={scope ?? undefined}
                archived={readOnly || filtering} selected={selectedPapers} onChanged={libraryChanged} />
            </FilterBar>

            <div className={styles.selection} role="group" aria-label={t('pages.literature.batch_actions')}
              data-selected={selected.size>0}>
              <div className={styles.pickGroup}>
                <Button size="sm" variant="ghost" aria-pressed={allOnPage} disabled={locked || !papers.length}
                  onClick={()=>togglePage(!allOnPage)}>
                  {t(allOnPage ? 'pages.literature.unselect_page' : 'pages.literature.select_all_page')}
                </Button>
                {total>papers.length && selected.size<total && <Button size="sm" disabled={locked}
                  aria-busy={selecting} onClick={()=>void selectAll()}>
                  {t('pages.literature.select_filtered',{count:total})}
                </Button>}
                {selected.size>0 && <>
                  <strong aria-live="polite">{t('pages.literature.import_selected_count',{count:selected.size})}</strong>
                  <Button variant="ghost" size="sm" disabled={selecting} onClick={()=>setSelected(new Map())}>
                    {t('pages.literature.btn_clear_selection')}
                  </Button>
                </>}
              </div>
              <div className={styles.pickGroup}>
                <BatchReading key={resolvedProjectId} projectId={resolvedProjectId} disabled={readOnly || locked}
                  initiallyEmpty={!selected.size}
                  targets={(selected.size ? selectedPapers : papers).map(paper => ({
                    paperId:paper.id,title:paperDisplay(paper).title || t('pages.paper.untitled')
                  }))} />
                <ReadingJobs key={'jobs-' + resolvedProjectId} projectId={resolvedProjectId} disabled={readOnly}/>
                <Button variant={selected.size ? 'danger' : 'secondary'} icon={iconFor('trash')} size="sm"
                  disabled={!selected.size || readOnly || locked} onClick={()=>setUnlinkTargets(selectedPapers)}>
                  {t('pages.literature.batch_remove')}
                </Button>
              </div>
              {selected.size>0 && <div className={styles.extraActions}>
                <Button size="sm" disabled={locked} onClick={()=>setTab('matrix')}>{t('matrix.compare')}</Button>
                <Button size="sm" icon={iconFor('folderOpen')} disabled={readOnly || locked}
                  onClick={()=>setFiling(selectedPapers.map(paper=>paper.id))}>{t('pages.literature.file_selected')}</Button>
                <Button size="sm" icon={iconFor('edit')} disabled={!canEdit || locked}
                  onClick={()=>setDialog({kind:'edit',papers:selectedPapers})}>{t('pages.literature.tags_and_reading')}</Button>
              </div>}
            </div>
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
                    <Button variant="primary" disabled={readOnly} onClick={() => setImportOpen(true)}>
                      {t('pages.literature.btn_import')}
                    </Button>
                  )
                }
              />
            ) : (
              <>
                <ProjectPapersTable
                  projectId={resolvedProjectId}
                  papers={papers}
                  folderPaths={tree.paths}
                  archived={readOnly}
                  onEdit={canEdit ? (paper) => setDialog({ kind: 'edit', papers: [paper] }) : undefined}
                  onUnmerge={(paper) => setDialog({ kind: 'unmerge', paper })}
                  onPin={paper => pin.mutate({ project: resolvedProjectId, paper })}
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
                  onTogglePage={togglePage}
                  selectionDisabled={locked}
                  onOpenPaper={openPaper}
                  onOpenPdf={openPdf}
                  onUnlink={(paper) => setUnlinkTargets([paper])}
                />
                <div className={styles.batchRow}>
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

      {dialog?.kind === 'edit' && <OrganizePapersDialog {...dialogProps} papers={dialog.papers} tags={tags} />}
      {dialog?.kind === 'unmerge' && <UnmergeDialog {...dialogProps} paper={dialog.paper} />}
      {dialog?.kind === 'smart' && (
        <SmartFolderDialog {...dialogProps} folder={dialog.folder} filters={filters}
          onChanged={() => void organization.refetch()} />
      )}

      {filing && <FilePapersDialog projectId={resolvedProjectId} tree={tree} scope={scope} archived={readOnly}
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
