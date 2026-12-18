/**
 * PDF route: pdf.js reader, persistent highlights and the one-click actions on
 * a selection. A highlight is stored with the page number, normalized rects
 * and the quote; "Paper Note excerpt" inserts the quote plus a
 * `ros://paper/<id>#page=N&annotation=ID` link into the Paper Note body, and "Idea evidence"
 * creates evidence with the paper source locator. The route's `?page=N` hint is
 * consumed once, for the paper it arrived with.
 */

import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useLocation, useNavigate, useSearchParams } from 'react-router-dom'

import type { EvidenceDirection, PaperAnnotation } from '@researchos/shared'

import {
  Badge,
  Banner,
  Button,
  EmptyState,
  ErrorState,
  IconButton,
  Modal,
  Page,
  PageHeader,
  SelectField,
  Skeleton,
  Tabs
} from '../../../design/components'
import { iconFor } from '../../../app/icons'
import { useCurrentProject } from '../../../app/useCurrentProject'
import { useT } from '../../../i18n'
import { queryKeys } from '../../../lib/query'
import { consumePaperLocation, hasPaperLocation, readPaperLocation, resolvePaperLocation, type PaperLocation } from '../../../lib/paper-location'
import { readStorage, writeStorage } from '../../../lib/storage'
import { rememberWork, useWorkspaceStatus } from '../../../lib/work-resume'
import { routeHref } from '../../../routes'
import { pushToast } from '../../../state/toasts'
import { PluginFrame } from '../../../plugins'
import { ipc } from '../../../lib/ipc'
import { paperApi } from '../api'
import { resolveEvidenceHref } from '../../ideas/evidence-link'
import { rosAssetUrl } from '../../literature/model'
import { useMatrixNavigation } from '../../literature/matrix/navigation'
import type { PdfFit, PdfSelection } from './PdfCanvas'
import type { PageSearch } from './PdfFind'
import { PdfNote, usePdfNote } from './PdfNote'
import { PdfSplit } from './PdfSplit'
import styles from '../paper.module.css'

const PdfCanvas = lazy(() => import('./PdfCanvas'))

const ZOOM_STEP = 0.25
const MIN_ZOOM = 0.5
const MAX_ZOOM = 4

function sameSelection(left: PdfSelection, right: PdfSelection): boolean {
  return left.pageNo === right.pageNo && left.quote === right.quote &&
    left.rects.length === right.rects.length && left.rects.every((rect, index) => {
      const other = right.rects[index]
      return other !== undefined && Math.abs(rect.x - other.x) < 0.001 && Math.abs(rect.y - other.y) < 0.001 &&
        Math.abs(rect.width - other.width) < 0.001 && Math.abs(rect.height - other.height) < 0.001
    })
}

function pageHint(params: URLSearchParams): number | null {
  return readPaperLocation(params).page
}

function readProgress(key: string): { page: number; zoom: number; fit: PdfFit } {
  const defaults = { page: 1, zoom: 1, fit: 'width' } as const
  try {
    const saved = JSON.parse(readStorage(key) ?? 'null')
    if (!saved || !Number.isFinite(Date.parse(saved.at))) return defaults
    return {
      page: Number.isSafeInteger(saved.page) && saved.page > 0 ? saved.page : defaults.page,
      zoom: Number.isFinite(saved.zoom) ? Math.max(MIN_ZOOM, Math.min(MAX_ZOOM, saved.zoom)) : defaults.zoom,
      fit: saved.fit === 'none' || saved.fit === 'page' ? saved.fit : defaults.fit
    }
  } catch {
    return defaults
  }
}

export default function PdfPage({
  projectId,
  entityId
}: {
  readonly projectId?: string
  readonly entityId?: string
}): JSX.Element {
  const { projectId: currentProjectId, archived } = useCurrentProject()
  const resolvedProjectId = projectId ?? currentProjectId
  const paperId = entityId ?? ''
  const workspace = useWorkspaceStatus()
  if (workspace.isPending) return <Page><Skeleton rows={8} /></Page>
  const root = workspace.data?.open ? workspace.data.root : null
  const progressKey = 'researchos.pdf.v1:' + JSON.stringify([root, resolvedProjectId, paperId])
  return (
    <PdfReader
      key={progressKey}
      root={root}
      progressKey={progressKey}
      resolvedProjectId={resolvedProjectId}
      paperId={paperId}
      archived={archived}
    />
  )
}

function PdfReader({ resolvedProjectId, paperId, archived, root, progressKey }: {
  root: string | null
  progressKey: string
  resolvedProjectId: string | null
  paperId: string
  archived: boolean
}): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const queryClient = useQueryClient()
  const [searchParams, setSearchParams] = useSearchParams()
  const navigationState = useLocation().state as { searchQuery?: string } | null
  const matrix = useMatrixNavigation(resolvedProjectId)

  const [initial] = useState(() => readProgress(progressKey))
  const [pageNo, setPageNoState] = useState(() => pageHint(searchParams) ?? initial.page)
  const [pageInput, setPageInput] = useState<string | null>(null)
  const [pageCount, setPageCount] = useState(0)
  const [zoom, setZoom] = useState(initial.zoom)
  const [fit, setFit] = useState(initial.fit)
  const [scale, setScale] = useState(1)
  const [rendering, setRendering] = useState(false)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [selection, setSelection] = useState<PdfSelection | null>(null)
  const [focusAnnotation, setFocusAnnotation] = useState<{ id: string } | null>(null)
  const [search, setSearch] = useState<PageSearch | null>(null)
  const [locationExpired, setLocationExpired] = useState(false)
  const [actionError, setActionError] = useState<string | null>(null)
  const [busyAction, setBusyAction] = useState<'highlight' | 'remove' | 'excerpt' | 'savingExcerpt' | 'evidence' | null>(null)
  const [panel, setPanel] = useState(() => {
    const pluginId = searchParams.get('reader')
    return pluginId ? 'reader:' + pluginId : 'highlights'
  })
  const [pageText, setPageText] = useState({ page: 0, text: '' })
  const onPageText = useCallback((page: number, text: string) => {
    setPageText(current => current.page === page && current.text === text ? current : { page, text })
  }, [])
  const plugins = useQuery({
    queryKey: queryKeys.plugins.list,
    queryFn: () => ipc.invoke('plugins.list'),
    retry: false
  })
  const readers = (plugins.data ?? []).flatMap(plugin => {
    const { renderer, granted } = plugin
    if (!plugin.enabled || !renderer || !granted.includes('literature.read')) return []
    const slot = plugin.contributions.inspector?.find(entry =>
      entry.id.startsWith('pdf.') && entry.entry === 'renderer' &&
      (entry.permissions ?? []).every(scope => granted.includes(scope))
    )
    return slot ? [{ id: 'reader:' + plugin.id, label: slot.title, pluginId: plugin.id, renderer }] : []
  })
  const reader = readers.find(entry => entry.id === panel)
  const [expanded, setExpanded] = useState(true)
  const noteModel = usePdfNote(resolvedProjectId, paperId, archived || !root)
  const pendingExcerpt = useRef<{
    selection: PdfSelection
    annotation: PaperAnnotation
    noteId: string
  } | null>(null)
  const lastAnnotation = useRef<{ selection: PdfSelection; annotation: PaperAnnotation } | null>(null)

  const [evidenceOpen, setEvidenceOpen] = useState(false)
  const [evidenceIdeaId, setEvidenceIdeaId] = useState('')
  const [evidenceDirection, setEvidenceDirection] = useState<EvidenceDirection>('support')
  const [evidenceContent, setEvidenceContent] = useState('')
  const [evidenceError, setEvidenceError] = useState<string | null>(null)
  const unlinkedEvidence = useRef<{ key: string; id: string } | null>(null)

  const viewerRef = useRef<HTMLElement>(null)

  const paperQuery = useQuery({
    queryKey: queryKeys.literature.paper(resolvedProjectId ?? 'none', paperId),
    queryFn: () => paperApi.get(resolvedProjectId as string, paperId),
    enabled: resolvedProjectId !== null && paperId !== ''
  })

  const annotationsQuery = useQuery({
    queryKey: ['literature', resolvedProjectId ?? 'none', 'annotations', paperId],
    queryFn: () => paperApi.annotations(resolvedProjectId as string, paperId),
    enabled: resolvedProjectId !== null && paperId !== ''
  })

  const ideasQuery = useQuery({
    queryKey: ['ideas', resolvedProjectId ?? 'none', 'list', { pdfEvidence: true }],
    queryFn: () => paperApi.ideas(resolvedProjectId as string),
    enabled: resolvedProjectId !== null && evidenceOpen
  })

  const clearSelection = useCallback(() => {
    setSelection(null)
    window.getSelection()?.removeAllRanges()
  }, [])

  const setPageNo = useCallback((next: number) => {
    if (next !== pageNo) clearSelection()
    setPageNoState(next)
    setPageInput(null)
  }, [clearSelection, pageNo])

  const jumpToPage = useCallback(
    (next: number) => {
      if (pageCount === 0) return
      const clamped = Math.max(1, Math.min(pageCount, next))
      setPageNo(clamped)
      setFocusAnnotation(null)
      setLocationExpired(false)
      if (clamped !== pageNo) setSearch((prev) => prev?.scope === 'page' ? null : prev)
    },
    [pageCount, pageNo, setPageNo]
  )

  const openLocation = useCallback((location: PaperLocation): void => {
    if (pageCount === 0 || resolvedProjectId === null) return
    const resolved = resolvePaperLocation(location, paperId, resolvedProjectId, annotationsQuery.data ?? [], pageCount, pageNo)
    setPageNo(resolved.page)
    setFocusAnnotation(resolved.annotation ? { id: resolved.annotation } : null)
    setSearch(resolved.query ? { query: resolved.query, offset: resolved.offset, scope: 'page' } : null)
    setLocationExpired(resolved.expired)
  }, [pageCount, pageNo, paperId, resolvedProjectId, annotationsQuery.data, setPageNo])

  const openReference = (page: number, id?: string, location?: PaperLocation): void => {
    openLocation(location ?? { page, annotation: id })
  }

  const closeSearch = (): void => {
    setSearch(null)
    viewerRef.current?.focus()
  }

  const showPanel = (next: string): void => {
    if (next === 'note') noteModel.open()
    setPanel(next)
    setExpanded(true)
  }

  useEffect(() => {
    const params = new URLSearchParams(searchParams)
    if (navigationState?.searchQuery) params.set('q', navigationState.searchQuery)
    const location = readPaperLocation(params)
    if (!hasPaperLocation(location) || pageCount === 0 || (location.annotation && annotationsQuery.isPending)) return
    openLocation(location)
    setSearchParams(consumePaperLocation(searchParams), { replace: true, state: matrix.view ? matrix.state : null })
  }, [pageCount, searchParams, annotationsQuery.isPending, openLocation, setSearchParams, navigationState?.searchQuery, matrix.view, matrix.state])

  useEffect(() => {
    if (!root || !resolvedProjectId || !paperQuery.data || pageCount === 0 ||
        pageNo > pageCount || pageHint(searchParams) !== null || loadError !== null) return
    writeStorage(progressKey, JSON.stringify({ page: pageNo, zoom, fit, at: new Date().toISOString() }))
    rememberWork(root, {
      kind: 'pdf', projectId: resolvedProjectId, entityId: paperId,
      title: paperQuery.data.title || t('pages.paper.untitled'), page: pageNo
    })
  }, [root, resolvedProjectId, paperId, progressKey, pageCount, pageNo, zoom, fit, loadError, paperQuery.data, searchParams, t])

  useEffect(() => {
    if (pageCount === 0 || loadError !== null || evidenceOpen) return
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.defaultPrevented || event.altKey) return
      const target = event.target
      const viewer = viewerRef.current
      if (
        viewer === null ||
        (target instanceof Node && target !== document.body && !viewer.contains(target))
      ) {
        return
      }
      if (event.ctrlKey || event.metaKey) {
        if (event.key.toLowerCase() !== 'f' || event.shiftKey) return
        event.preventDefault()
        const input = viewer.querySelector<HTMLInputElement>('input[type="search"]')
        if (input) {
          input.focus()
          input.select()
        } else {
          setFocusAnnotation(null)
          setLocationExpired(false)
          setSearch({ query: '' })
        }
        return
      }
      if (
        target instanceof HTMLElement &&
        (target.isContentEditable ||
          target.tagName === 'INPUT' ||
          target.tagName === 'TEXTAREA' ||
          target.tagName === 'SELECT' ||
          target.tagName === 'BUTTON' ||
          target.tagName === 'A')
      ) {
        return
      }
      const selected = window.getSelection()
      if (selected !== null && selected.type === 'Range') return
      let next: number
      if (event.key === 'ArrowRight' || event.key === 'PageDown') {
        next = pageNo + 1
      } else if (event.key === 'ArrowLeft' || event.key === 'PageUp') {
        next = pageNo - 1
      } else {
        return
      }
      event.preventDefault()
      jumpToPage(next)
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [jumpToPage, pageNo, pageCount, loadError, evidenceOpen])

  const onPageCount = useCallback((count: number) => {
    setPageCount(count)
    if (count > 0) setPageNoState((current) => Math.min(current, count))
  }, [])
  const onScale = useCallback((next: number) => setScale(next), [])
  const onSelection = useCallback((next: PdfSelection | null) => setSelection(next), [])
  const onRendering = useCallback((next: boolean) => setRendering(next), [])
  const onError = useCallback((message: string) => {
    setLoadError(message)
    setRendering(false)
  }, [])

  const invalidateAnnotations = useCallback(() => {
    if (resolvedProjectId === null) return
    void queryClient.invalidateQueries({
      queryKey: ['literature', resolvedProjectId, 'annotations', paperId]
    })
  }, [paperId, queryClient, resolvedProjectId])

  const ensureAnnotation = async (current: PdfSelection, evidence = false): Promise<PaperAnnotation> => {
    if (resolvedProjectId === null) throw new Error('no project')
    const previous = lastAnnotation.current
    if (previous && sameSelection(previous.selection, current) && (!evidence || !previous.annotation.evidenceId)) {
      return previous.annotation
    }
    const matches = (item: PaperAnnotation): boolean =>
      (!evidence || !item.evidenceId) && sameSelection(item, current)
    const known = annotationsQuery.isPending ? (await annotationsQuery.refetch()).data : annotationsQuery.data
    let annotation = known?.find(matches)
    if (!annotation) {
      try {
        annotation = await paperApi.createAnnotation(resolvedProjectId, paperId, current)
      } catch (cause) {
        // A lost response is ambiguous. Check the persisted selection before asking for a retry.
        const refreshed = await annotationsQuery.refetch()
        annotation = refreshed.data?.find(matches)
        if (!annotation) throw cause
      }
      // Keep a confirmed highlight visible even when saving the excerpt or its link fails.
      const confirmed = annotation
      queryClient.setQueryData<PaperAnnotation[]>(
        ['literature', resolvedProjectId, 'annotations', paperId],
        (items = []) => items.some((item) => item.id === confirmed.id)
          ? items
          : [...items, confirmed].sort((a, b) => a.pageNo - b.pageNo)
      )
    }
    lastAnnotation.current = { selection: current, annotation }
    return annotation
  }

  const removeHighlight = async (annotation: PaperAnnotation): Promise<void> => {
    if (!resolvedProjectId || archived || busyAction !== null) return
    setBusyAction('remove')
    setActionError(null)
    try {
      const key = ['literature', resolvedProjectId, 'annotations', paperId]
      await queryClient.cancelQueries({ queryKey: key })
      const { deleted } = await paperApi.deleteAnnotation(resolvedProjectId, annotation.id)
      if (!deleted) {
        invalidateAnnotations()
        return
      }
      if (lastAnnotation.current?.annotation.id === annotation.id) lastAnnotation.current = null
      setFocusAnnotation((focus) => focus?.id === annotation.id ? null : focus)
      queryClient.setQueryData<PaperAnnotation[]>(key, (items) =>
        items?.filter((item) => item.id !== annotation.id)
      )
      if (selection && sameSelection(annotation, selection)) clearSelection()
      invalidateAnnotations()
    } catch (cause) {
      setActionError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusyAction(null)
    }
  }

  const highlight = async (): Promise<void> => {
    if (selection === null || resolvedProjectId === null) return
    setBusyAction('highlight')
    setActionError(null)
    try {
      await ensureAnnotation(selection)
      invalidateAnnotations()
      clearSelection()
    } catch (cause) {
      setActionError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusyAction(null)
    }
  }

  const appendExcerpt = async (): Promise<void> => {
    if (selection === null || !resolvedProjectId || noteModel.readOnly || busyAction !== null) return
    setBusyAction('excerpt')
    setActionError(null)
    showPanel('note')
    try {
      const note = await noteModel.ensureNote()
      const annotation = await ensureAnnotation(selection)
      pendingExcerpt.current = { selection, annotation, noteId: note.note.id }
      setBusyAction('savingExcerpt')
    } catch (cause) {
      setActionError(cause instanceof Error ? cause.message : String(cause))
      setBusyAction(null)
    }
  }

  // Note creation and annotation IPC can finish after the user has typed again.
  // Append to the connected editor's latest buffer, once, using the ID as a retry marker.
  const { editor, readOnly } = noteModel
  useEffect(() => {
    if (!pendingExcerpt.current || !resolvedProjectId || busyAction !== 'savingExcerpt') return
    if (readOnly || noteModel.query.isError || (editor.ready && editor.noteId !== pendingExcerpt.current.noteId)) {
      pendingExcerpt.current = null
      setBusyAction(null)
      setActionError(t('pages.paper.banner_save_fail'))
      return
    }
    if (!editor.ready) return
    const { annotation, noteId, selection: selected } = pendingExcerpt.current
    pendingExcerpt.current = null
    const link = `ros://paper/${paperId}#page=${selected.pageNo}&annotation=${encodeURIComponent(annotation.id)}`
    if (!editor.text.includes(`(${link})`)) {
      const quoted = selected.quote.split(/\r?\n/u).map((line) => `> ${line}`).join('\n')
      const marker = t('pages.pdf.page_marker', { page: selected.pageNo })
      const separator = editor.text === '' || editor.text.endsWith('\n\n') ? '' : editor.text.endsWith('\n') ? '\n' : '\n\n'
      editor.change(`${editor.text}${separator}${quoted}\n\n[${marker}](${link})\n`)
    }
    void editor.flush().then(async (saved) => {
      if (!saved) return
      if (annotation.noteId !== noteId) {
        const updated = await paperApi.updateAnnotation(resolvedProjectId, annotation.id, { noteId })
        lastAnnotation.current = { selection: selected, annotation: updated }
      }
      invalidateAnnotations()
      clearSelection()
      pushToast({ tone: 'success', title: t('pages.pdf.excerpt_saved') })
    }).catch((cause: unknown) => {
      setActionError(cause instanceof Error ? cause.message : String(cause))
    }).finally(() => setBusyAction(null))
  }, [busyAction, resolvedProjectId, readOnly, noteModel.query.isError, editor.ready, editor.noteId,
    editor.text, editor.change, editor.flush, paperId, t, clearSelection, invalidateAnnotations])

  const openEvidence = (): void => {
    if (selection === null) return
    setEvidenceIdeaId('')
    setEvidenceDirection('support')
    setEvidenceContent(selection.quote)
    setEvidenceError(null)
    setEvidenceOpen(true)
  }

  const submitEvidence = async (): Promise<void> => {
    if (selection === null || resolvedProjectId === null) return
    if (evidenceIdeaId === '') {
      setEvidenceError(t('pages.pdf.evidence_idea_required'))
      return
    }
    setBusyAction('evidence')
    setEvidenceError(null)
    try {
      const annotation = await ensureAnnotation(selection, true)
      const content = evidenceContent.trim() || selection.quote
      const key = JSON.stringify([annotation.id, evidenceIdeaId, evidenceDirection, content])
      if (unlinkedEvidence.current?.key !== key) {
        const evidence = await paperApi.createEvidence({
          projectId: resolvedProjectId,
          ideaId: evidenceIdeaId,
          direction: evidenceDirection,
          content,
          source: {
            type: 'paper',
            id: paperId,
            locator: { pageNo: selection.pageNo, rects: selection.rects }
          }
        })
        unlinkedEvidence.current = { key, id: evidence.id }
      }
      const updated = await paperApi.updateAnnotation(resolvedProjectId, annotation.id, {
        evidenceId: unlinkedEvidence.current.id
      })
      unlinkedEvidence.current = null
      lastAnnotation.current = { selection, annotation: updated }
      void queryClient.invalidateQueries({ queryKey: queryKeys.ideas.all(resolvedProjectId) })
      void queryClient.invalidateQueries({ queryKey: ['project', resolvedProjectId, 'context', 'paper', paperId] })
      invalidateAnnotations()
      setEvidenceOpen(false)
      clearSelection()
      pushToast({ tone: 'success', title: t('pages.pdf.evidence_created') })
    } catch (cause) {
      setEvidenceError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusyAction(null)
    }
  }

  const followEvidence = async (evidenceId: string): Promise<void> => {
    if (!resolvedProjectId) return
    setActionError(null)
    try {
      const path = await resolveEvidenceHref(resolvedProjectId, evidenceId)
      if (path) navigate(path)
    } catch (cause) {
      setActionError(cause instanceof Error ? cause.message : String(cause))
    }
  }

  const annotations = annotationsQuery.data ?? []
  const pageAnnotations = useMemo(
    () => annotationsQuery.data?.filter((annotation) => annotation.pageNo === pageNo) ?? [],
    [annotationsQuery.data, pageNo]
  )
  const selectedHighlight = selection && pageAnnotations.find((item) => sameSelection(item, selection))
  const ideas = ideasQuery.data?.items ?? []

  const readerContext = useMemo(() => ({
    projectId: resolvedProjectId,
    paperId,
    page: pageNo,
    pageCount,
    title: paperQuery.data?.title ?? '',
    archived,
    quote: selection?.pageNo === pageNo ? selection.quote.slice(0, 12000) : '',
    text: pageText.page === pageNo ? pageText.text : '',
    annotations: annotationsQuery.data?.map(({ id, quote, pageNo, color }) => ({ id, quote, pageNo, color })) ?? []
  }), [resolvedProjectId, paperId, pageNo, pageCount, paperQuery.data?.title, archived, selection, pageText, annotationsQuery.data])
  const readerEvents = useMemo(() => [{ type: 'reader.context', payload: readerContext }], [readerContext])

  if (resolvedProjectId === null || paperId === '') {
    return (
      <Page>
        <EmptyState
          title={t('pages.paper.needs_project_title')}
          description={t('pages.paper.needs_project_reason')}
        />
      </Page>
    )
  }

  if (paperQuery.isPending) {
    return (
      <Page>
        <PageHeader title={t('pages.pdf.title')} />
        <Skeleton rows={8} />
      </Page>
    )
  }

  if (paperQuery.isError) {
    return (
      <Page>
        <ErrorState
          title={t('pages.pdf.load_fail')}
          message={paperQuery.error instanceof Error ? paperQuery.error.message : undefined}
          onRetry={() => void paperQuery.refetch()}
          retryLabel={t('pages.literature.btn_retry')}
        />
      </Page>
    )
  }

  const paper = paperQuery.data
  const backHref = routeHref('paper', { projectId: resolvedProjectId, entityId: paperId })
  const paperTitle = paper.title || t('pages.paper.untitled')
  const canRead = paper.filePath !== null && paper.fileState !== 'missing'

  return (
    <Page>
      <PageHeader
        title={paperTitle}
        actions={
          <Button
            variant="secondary"
            onClick={() => {
              if (matrix.back) return matrix.back()
              if (backHref !== undefined) navigate(backHref)
            }}
          >
            {t(matrix.back ? 'matrix.back' : 'pages.pdf.btn_paper')}
          </Button>
        }
      />

      {archived && <Banner tone="warning">{t('pages.literature.archived_banner')}</Banner>}
      {actionError !== null && (
        <Banner tone="danger" title={t('pages.pdf.action_fail')}>
          {actionError}
        </Banner>
      )}
      {annotationsQuery.isError && (
        <Banner tone="warning" title={t('pages.pdf.annotations_fail')}>
          {annotationsQuery.error instanceof Error ? annotationsQuery.error.message : undefined}
        </Banner>
      )}

      {!canRead || paper.filePath === null ? (
        <EmptyState
          title={t('pages.paper.text_missing_title')}
          description={t('pages.paper.text_missing_reason')}
          action={
            <Button
              variant="secondary"
              onClick={() => {
                if (backHref !== undefined) navigate(backHref)
              }}
            >
              {t('pages.pdf.btn_paper')}
            </Button>
          }
        />
      ) : (
        <PdfSplit expanded={expanded}>
          <section
            ref={viewerRef}
            className={styles.viewerCard}
            tabIndex={-1}
            aria-label={t('pages.pdf.reader')}
          >
            <div className={styles.toolbar}>
              <IconButton
                icon={iconFor('chevronLeft')}
                label={t('pages.pdf.prev_page')}
                size="sm"
                disabled={pageNo <= 1}
                onClick={() => jumpToPage(pageNo - 1)}
              />
              <input
                className={styles.pageInput}
                aria-label={t('pages.pdf.page_label')}
                inputMode="numeric"
                disabled={pageCount === 0}
                value={pageInput ?? String(pageNo)}
                onChange={(event) => setPageInput(event.target.value.replace(/[^\d]/gu, ''))}
                onKeyDown={(event) => {
                  if (event.key !== 'Enter') return
                  const parsed = Number.parseInt(event.currentTarget.value, 10)
                  if (Number.isFinite(parsed)) jumpToPage(parsed)
                  else setPageInput(null)
                }}
                onBlur={(event) => {
                  const parsed = Number.parseInt(event.currentTarget.value, 10)
                  if (Number.isFinite(parsed)) jumpToPage(parsed)
                  else setPageInput(null)
                }}
              />
              <span className={styles.pageTotal}>
                / {pageCount === 0 ? '—' : pageCount}
              </span>
              <IconButton
                icon={iconFor('chevronRight')}
                label={t('pages.pdf.next_page')}
                size="sm"
                disabled={pageCount === 0 || pageNo >= pageCount}
                onClick={() => jumpToPage(pageNo + 1)}
              />
              <span className={styles.toolbarSpacer} />
              <Button
                variant="ghost"
                size="sm"
                aria-label={t('pages.pdf.zoom_out')}
                disabled={scale <= MIN_ZOOM}
                onClick={() => {
                  setFit('none')
                  setZoom(Math.max(MIN_ZOOM, Number((scale - ZOOM_STEP).toFixed(2))))
                }}
              >
                −
              </Button>
              <span className={styles.pageTotal}>{Math.round(scale * 100)}%</span>
              <Button
                variant="ghost"
                size="sm"
                aria-label={t('pages.pdf.zoom_in')}
                disabled={scale >= MAX_ZOOM}
                onClick={() => {
                  setFit('none')
                  setZoom(Math.min(MAX_ZOOM, Number((scale + ZOOM_STEP).toFixed(2))))
                }}
              >
                +
              </Button>
              <Button
                variant="secondary"
                size="sm"
                aria-pressed={fit === 'width'}
                onClick={() => setFit('width')}
              >
                {t('pages.pdf.fit_width')}
              </Button>
              <Button
                variant="secondary"
                size="sm"
                aria-pressed={fit === 'page'}
                onClick={() => setFit('page')}
              >
                {t('pages.pdf.fit_page')}
              </Button>
              <IconButton
                icon={iconFor('search')}
                label={t('pages.pdf.find')}
                size="sm"
                active={search !== null}
                onClick={() => {
                  setFocusAnnotation(null)
                  setLocationExpired(false)
                  if (search) closeSearch()
                  else setSearch({ query: '' })
                }}
              />
              <IconButton
                icon={iconFor('sidebar')}
                label={t(expanded ? 'pages.pdf.hide_sidebar' : 'pages.pdf.show_sidebar')}
                size="sm"
                aria-expanded={expanded}
                onClick={() => setExpanded(!expanded)}
              />
            </div>
            {/* Keep the indicator out of flow: wrapping a toolbar changes the measured canvas height. */}
            {rendering && <span className={styles.renderStatus} role="status">{t('pages.pdf.rendering')}</span>}

            {locationExpired && <Banner tone="warning">{t('pages.pdf.location_expired')}</Banner>}
            {loadError !== null ? (
              <div className={styles.canvasArea}>
                <ErrorState
                  title={t('pages.pdf.load_fail')}
                  message={loadError}
                  onRetry={() => {
                    setPageCount(0)
                    setLoadError(null)
                    void paperQuery.refetch()
                  }}
                  retryLabel={t('pages.literature.btn_retry')}
                />
              </div>
            ) : (
              <Suspense
                fallback={
                  <div className={styles.canvasArea}>
                    <Skeleton rows={8} />
                  </div>
                }
              >
                <PdfCanvas
                  key={JSON.stringify([progressKey, paper.filePath, paper.fileHash ?? [paper.fileSize, paper.updatedAt]])}
                  fileHash={paper.fileHash}
                  documentVersion={JSON.stringify([progressKey, paper.filePath, paper.fileHash ?? [paper.fileSize, paper.updatedAt]])}
                  url={rosAssetUrl(paper.filePath)}
                  pageNo={pageNo}
                  zoom={zoom}
                  fit={fit}
                  annotations={pageAnnotations}
                  focusAnnotation={focusAnnotation}
                  search={search}
                  onSearchChange={setSearch}
                  onSearchJump={setPageNo}
                  onCloseSearch={closeSearch}
                  onPageCount={onPageCount}
                  onPageText={reader && expanded ? onPageText : undefined}
                  onScale={onScale}
                  onSelection={onSelection}
                  onError={onError}
                  onRendering={onRendering}
                />
              </Suspense>
            )}

            {selection !== null && (
              <div className={styles.selectionBar} role="toolbar" aria-label={t('pages.pdf.selection_actions')}>
                <span className={styles.selectionQuote} title={selection.quote}>
                  {selection.quote}
                </span>
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={archived || busyAction !== null}
                  onClick={() => void (selectedHighlight ? removeHighlight(selectedHighlight) : highlight())}
                >
                  {t(selectedHighlight ? 'pages.pdf.remove_highlight' : 'pages.pdf.create_highlight')}
                </Button>
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={noteModel.readOnly || noteModel.busy || !!editor.conflict || busyAction !== null}
                  onClick={() => void appendExcerpt()}
                >
                  {t('pages.pdf.create_excerpt')}
                </Button>
                <Button
                  variant="primary"
                  size="sm"
                  disabled={archived || busyAction !== null}
                  onClick={openEvidence}
                >
                  {t('pages.pdf.create_evidence')}
                </Button>
              </div>
            )}
          </section>

          <aside className={styles.sidebar} aria-label={t('pages.pdf.sidebar')}>
            <div className={styles.sidebarHead}>
              <Tabs
                label={t('pages.pdf.sidebar')}
                value={reader?.id ?? (panel === 'note' ? 'note' : 'highlights')}
                onChange={showPanel}
                items={[
                  { id: 'highlights', label: t('pages.pdf.highlights') },
                  { id: 'note', label: t('pages.pdf.link_note') },
                  ...readers.map(({ id, label }) => ({ id, label }))
                ]}
              />
              {panel === 'highlights' && <Badge tone="neutral">{annotations.length}</Badge>}
            </div>
            {reader ? (
              <div className={styles.sidebarBody}>
                <PluginFrame
                  key={reader.pluginId}
                  pluginId={reader.pluginId}
                  entry={reader.renderer}
                  title={reader.label}
                  initialHeight={640}
                  theme={{ mode: document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light', tokens: {} }}
                  events={readerEvents}
                  invoke={async (method, params) => {
                    if (method === 'reader.current') return readerContext
                    if (method === 'reader.open') {
                      const target = params as {
                        projectId?: unknown
                        paperId?: unknown
                        page?: number
                        annotationId?: unknown
                      }
                      const page = target?.page
                      if (target?.projectId !== resolvedProjectId || target.paperId !== paperId ||
                          !page || !Number.isSafeInteger(page) || page < 1 || page > pageCount) {
                        throw new Error('Invalid PDF destination')
                      }
                      const annotation = annotations.find(a => a.id === target.annotationId && a.pageNo === page)
                      openReference(page, annotation?.id)
                      return { opened: true }
                    }
                    return ipc.invoke('plugins.rpc.call', { pluginId: reader.pluginId, method, params })
                  }}
                />
              </div>
            ) : panel === 'note' ? (
              <PdfNote projectId={resolvedProjectId} paperId={paperId} model={noteModel} onJump={openReference} />
            ) : (
            <div className={styles.sidebarBody}>
              {annotationsQuery.isPending ? (
                <Skeleton rows={4} />
              ) : annotations.length === 0 ? (
                <p className={styles.muted}>{t('pages.pdf.highlight_empty')}</p>
              ) : (
                annotations.map((annotation) => {
                  const noteHref =
                    annotation.noteId === null
                      ? undefined
                      : routeHref('note', {
                          projectId: resolvedProjectId,
                          entityId: annotation.noteId
                        })
                  const evidenceId = annotation.evidenceId
                  return (
                    <article key={annotation.id} className={styles.annotation}>
                      <button
                        type="button"
                        className={styles.annotationButton}
                        disabled={pageCount === 0 || annotation.pageNo > pageCount}
                        onClick={() => openReference(annotation.pageNo, annotation.id)}
                      >
                        {annotation.quote}
                      </button>
                      <div className={styles.annotationMeta}>
                        <span>
                          {t('pages.pdf.highlight_page', { page: annotation.pageNo })}
                        </span>
                        {noteHref !== undefined && (
                          <button
                            type="button"
                            className={styles.linkBadge}
                            onClick={() => navigate(noteHref + '?annotation=' + encodeURIComponent(annotation.id))}
                          >
                            {t('pages.pdf.link_note')}
                          </button>
                        )}
                        {evidenceId && (
                          <button
                            type="button"
                            className={styles.linkBadge}
                            onClick={() => void followEvidence(evidenceId)}
                          >
                            {t('pages.pdf.link_evidence')}
                          </button>
                        )}
                        <button
                          type="button"
                          className={styles.removeHighlight}
                          disabled={archived || busyAction !== null}
                          onClick={() => void removeHighlight(annotation)}
                        >
                          {t('pages.pdf.remove_highlight')}
                        </button>
                      </div>
                    </article>
                  )
                })
              )}
            </div>
            )}
          </aside>
        </PdfSplit>
      )}

      <Modal
        open={evidenceOpen}
        title={t('pages.pdf.evidence_title')}
        onClose={() => {
          if (busyAction === 'evidence') return
          setEvidenceOpen(false)
        }}
        footer={
          <>
            <Button
              variant="secondary"
              disabled={busyAction === 'evidence'}
              onClick={() => setEvidenceOpen(false)}
            >
              {t('pages.pdf.btn_cancel')}
            </Button>
            <Button
              variant="primary"
              disabled={busyAction === 'evidence' || evidenceIdeaId === ''}
              onClick={() => void submitEvidence()}
            >
              {t('pages.pdf.evidence_create')}
            </Button>
          </>
        }
      >
        <div className={styles.dialogForm}>
          {ideasQuery.isPending ? (
            <Skeleton rows={3} />
          ) : ideas.length === 0 ? (
            <Banner tone="warning">{t('pages.pdf.evidence_no_ideas')}</Banner>
          ) : (
            <SelectField
              label={t('pages.pdf.evidence_idea')}
              value={evidenceIdeaId}
              options={[
                { value: '', label: t('pages.pdf.evidence_choose_idea') },
                ...ideas.map((idea) => ({ value: idea.id, label: idea.title }))
              ]}
              onChange={setEvidenceIdeaId}
            />
          )}
          <SelectField
            label={t('pages.pdf.evidence_direction')}
            value={evidenceDirection}
            options={[
              { value: 'support', label: t('pages.pdf.direction_support') },
              { value: 'oppose', label: t('pages.pdf.direction_oppose') }
            ]}
            onChange={(value) => setEvidenceDirection(value as EvidenceDirection)}
          />
          <label className={styles.field}>
            <span className={styles.label}>{t('pages.pdf.evidence_content')}</span>
            <textarea
              className={styles.textarea}
              rows={5}
              value={evidenceContent}
              onChange={(event) => setEvidenceContent(event.target.value)}
            />
          </label>
          {evidenceError !== null && (
            <p className={styles.errorText} role="alert">
              {evidenceError}
            </p>
          )}
        </div>
      </Modal>
    </Page>
  )
}