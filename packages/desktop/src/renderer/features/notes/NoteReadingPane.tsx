import { lazy, Suspense, useCallback, useEffect, useRef, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import type { PaperAnnotation } from '@researchos/shared'
import { Banner, Button, IconButton, SelectField, Skeleton, TextInput } from '../../design/components'
import { iconFor } from '../../app/icons'
import { useT } from '../../i18n'
import { queryKeys } from '../../lib/query'
import { readStorage, writeStorage } from '../../lib/storage'
import { literatureApi } from '../literature/api'
import { rosAssetUrl } from '../literature/model'
import { paperApi } from '../paper/api'
import type { PdfFit, PdfSelection } from '../paper/pdf/PdfCanvas'
import type { PageSearch } from '../paper/pdf/PdfFind'
import { NoteDocument } from './NoteDocument'
import { notesApi } from './notes-api'
import { MarkdownPreview } from './MarkdownPreview'
import styles from './notes.module.css'

const PdfCanvas = lazy(() => import('../paper/pdf/PdfCanvas'))
const emptyAnnotations: readonly PaperAnnotation[] = []

function PdfReadingPane({ projectId, paperId, noteId, root, readOnly, visible, onInsert, initialPage }: {
  initialPage?: number
  projectId: string
  paperId: string
  noteId: string
  root: string | null
  readOnly: boolean
  visible: boolean
  onInsert: (text: string, quote: string, href: string, label: string) => boolean
}) {
  const t = useT()
  const client = useQueryClient()
  const viewerRef = useRef<HTMLElement>(null)
  const paper = useQuery({ queryKey: queryKeys.literature.paper(projectId, paperId), queryFn: () => paperApi.get(projectId, paperId) })
  const revision = paper.data?.revisionId
  const belongs = (item: PaperAnnotation) => item.locator?.revisionId ? item.locator.revisionId === revision :
    item.locator?.fileHash ? item.locator.fileHash === paper.data?.fileHash : !revision || revision === paper.data?.originalRevision
  const progressKey = 'researchos.lecture.page:' + JSON.stringify([root, projectId, noteId, paperId,
    ...(revision && revision !== paper.data?.originalRevision ? [revision] : [])])
  const [page, setPage] = useState(() => initialPage ?? Math.max(1, Number(readStorage(progressKey)) || 1))
  const [pageCount, setPageCount] = useState(0)
  const [search, setSearch] = useState<PageSearch | null>(null)
  const [fit, setFit] = useState<PdfFit>('width')
  const [zoom, setZoom] = useState(1)
  const [scale, setScale] = useState(1)
  const [selection, setSelection] = useState<PdfSelection | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const saved = useRef<{ selection: PdfSelection; annotation: PaperAnnotation } | null>(null)
  const annotations = useQuery({ queryKey: ['literature', projectId, 'annotations', paperId], queryFn: () => paperApi.annotations(projectId, paperId) })

  const onPageCount = useCallback((count: number) => {
    setPageCount(count)
    setPage(value => Math.max(1, Math.min(value, count)))
  }, [])
  const onRendering = useCallback(() => undefined, [])
  const jump = useCallback((next: number) => {
    setPage(next)
    setSelection(null)
    window.getSelection()?.removeAllRanges()
  }, [])
  const closeSearch = useCallback(() => { setSearch(null); viewerRef.current?.focus() }, [])
  const currentKey = useRef(progressKey)
  useEffect(() => {
    if (currentKey.current === progressKey) return
    currentKey.current = progressKey
    saved.current = null
    setSelection(null)
    setSearch(null)
    setPage(initialPage ?? Math.max(1, Number(readStorage(progressKey)) || 1))
  }, [progressKey,initialPage])
  useEffect(() => { if (pageCount > 0) writeStorage(progressKey, String(page)) }, [progressKey, page, pageCount])
  useEffect(() => { if (!visible) setSearch(null) }, [visible])

  const excerpt = async (highlight: boolean) => {
    if (readOnly || busy || !selection) return
    setBusy(true)
    setError('')
    try {
      let annotationId: string | undefined
      if (highlight) {
        if (saved.current?.selection !== selection) {
          const existing = annotations.data?.find(item => belongs(item) && item.pageNo === selection.pageNo && item.quote === selection.quote &&
            JSON.stringify(item.rects) === JSON.stringify(selection.rects))
          const annotation = existing ?? await paperApi.createAnnotation(projectId, paperId, {
            ...selection, noteId, ...(revision ? { locator:{revisionId:revision} } : {})
          })
          saved.current = { annotation, selection }
          await client.invalidateQueries({ queryKey: ['literature', projectId, 'annotations', paperId] })
        }
        annotationId = saved.current.annotation.id
      }
      const target = new URLSearchParams({ page: String(selection.pageNo), q: selection.quote })
      if (revision) target.set('revision',revision)
      if (annotationId) target.set('annotation', annotationId)
      const href = 'ros://paper/' + paperId + '#' + target.toString()
      const text = '\n\n' + selection.quote.split(/\r?\n/u).map(line => '> ' + line).join('\n') +
        '\n\n[' + t('pages.pdf.page_marker', { page: selection.pageNo }) + '](' + href + ')\n\n'
      if (!onInsert(text, selection.quote, href, t('pages.pdf.page_marker', { page: selection.pageNo }))) throw Error(t('lecture.save_first'))
      setSelection(null)
      window.getSelection()?.removeAllRanges()
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusy(false)
    }
  }

  if (paper.isPending) return <Skeleton rows={4} />
  if (paper.error || !paper.data?.linkedAt || !paper.data.filePath || paper.data.fileState === 'missing') {
    return <Banner tone="warning">{paper.error?.message ?? t('pages.paper.text_missing_reason')}</Banner>
  }
  const version = JSON.stringify([root, projectId, paperId, paper.data.filePath, paper.data.fileHash])
  // The document-search branch owns these canvas props. The shared adapter
  // keeps this pane on the same canvas and search lifecycle as the PDF reader.
  const documentSearch = { documentVersion: version, onSearchJump: jump, onCloseSearch: closeSearch }
  return <section ref={viewerRef} tabIndex={-1} className={styles.studyPdf} onKeyDown={event => {
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'f') {
      event.preventDefault()
      event.stopPropagation()
      const input = viewerRef.current?.querySelector<HTMLInputElement>('input[type="search"]')
      if (input) { input.focus(); input.select() }
      else setSearch({ query: '', offset: 0 })
    }
  }}>
    <div className={styles.studyToolbar}>
      <IconButton label={t('pages.pdf.prev_page')} size="sm" icon={iconFor('chevronLeft')} disabled={page <= 1} onClick={() => jump(page - 1)} />
      <span>{page} / {pageCount || '—'}</span>
      <IconButton label={t('pages.pdf.next_page')} size="sm" icon={iconFor('chevronRight')} disabled={!pageCount || page >= pageCount}
        onClick={() => jump(page + 1)} />
      <Button size="sm" disabled={scale <= 0.5} onClick={() => { setFit('none'); setZoom(Math.max(0.5, scale - 0.25)) }}>−</Button>
      <Button size="sm" disabled={scale >= 4} onClick={() => { setFit('none'); setZoom(Math.min(4, scale + 0.25)) }}>+</Button>
      <Button size="sm" onClick={() => setFit('width')}>{t('pages.pdf.fit_width')}</Button>
      <IconButton label={t('pages.pdf.find')} size="sm" icon={iconFor('search')} onClick={() => search ? closeSearch() : setSearch({ query: '', offset: 0 })} />
    </div>
    {error && <Banner tone="danger">{error}</Banner>}
    <Suspense fallback={<Skeleton rows={5} />}>
      <PdfCanvas {...documentSearch} key={version} fileHash={paper.data.fileHash} url={rosAssetUrl(paper.data.filePath,projectId,paperId,revision)} pageNo={page}
        zoom={zoom} fit={fit} annotations={annotations.data?.filter(item => belongs(item) && item.pageNo === page) ?? emptyAnnotations}
        focusAnnotation={null} search={search} onSearchChange={setSearch} onPageCount={onPageCount} onScale={setScale}
        onSelection={setSelection} onError={setError} onRendering={onRendering} />
    </Suspense>
    {selection && <div className={styles.studyToolbar}>
      <Button size="sm" disabled={readOnly || busy} onClick={() => void excerpt(false)}>{t('lecture.excerpt')}</Button>
      <Button variant="primary" size="sm" disabled={readOnly || busy} onClick={() => void excerpt(true)}>{t('lecture.highlight_excerpt')}</Button>
    </div>}
  </section>
}

export function NoteReadingPane({ projectId, noteId, root, handoutPaperId, initialPaper, initialNote, initialPage, readOnly, visible, onInsert, onOpenNote }: {
  initialPaper?: string
  initialNote?: string
  initialPage?: number
  projectId: string
  noteId: string
  root: string | null
  handoutPaperId?: string
  readOnly: boolean
  visible: boolean
  onInsert: (text: string, quote: string, href: string, label: string) => boolean
  onOpenNote: (noteId: string) => void
}) {
  const t = useT()
  const [kind, setKind] = useState<'paper' | 'note'>(initialNote ? 'note' : 'paper')
  const [paperId, setPaperId] = useState(initialPaper ?? handoutPaperId ?? '')
  const [secondId, setSecondId] = useState(initialNote ?? '')
  const [text, setText] = useState('')
  const papers = useQuery({
    queryKey: ['literature', projectId, 'studyPapers', text],
    queryFn: () => literatureApi.papers({ projectId, q: text || undefined, limit: 100, fileState: 'ok' }),
    enabled: visible && kind === 'paper'
  })
  const notes = useQuery({
    queryKey: ['notes', projectId, 'studyNotes', text],
    queryFn: () => notesApi.list(projectId, { q: text || undefined, limit: 100 }),
    enabled: visible && kind === 'note'
  })
  const body = useQuery({
    queryKey: ['notes', projectId, 'body', secondId],
    queryFn: () => notesApi.body(projectId, secondId),
    enabled: visible && kind === 'note' && !!secondId && secondId !== noteId
  })
  const second = useQuery({ queryKey: queryKeys.notes.detail(projectId, secondId),
    queryFn: () => notesApi.get(projectId, secondId), enabled: !!secondId && kind === 'note' })
  const available = kind === 'paper' ? (papers.data?.items ?? []).map(item => ({
    value: item.id, label: String(item.metadata.title ?? item.id)
  })) : (notes.data?.items ?? []).filter(item => item.id !== noteId).map(item => ({ value: item.id, label: item.title }))
  const selected = kind === 'paper' ? paperId : secondId
  return <div className={styles.studyPane} hidden={!visible}>
    <div className={styles.studyToolbar}>
      <SelectField label={t('lecture.second_pane')} value={kind} options={[
        { value: 'paper', label: t('lecture.handout') }, { value: 'note', label: t('lecture.other_note') }
      ]} onChange={value => { setKind(value as 'paper' | 'note'); setText('') }} />
      <TextInput type="search" label={t('pages.notes.field_search')} value={text} onChange={setText} />
      <SelectField label={t(kind === 'paper' ? 'lecture.handout' : 'lecture.other_note')} value={selected} options={[
        { value: '', label: t('lecture.none') }, ...available,
        ...(selected && !available.some(item => item.value === selected) ? [{ value: selected, label: selected }] : [])
      ]} onChange={value => kind === 'paper' ? setPaperId(value) : setSecondId(value)} />
      {kind === 'note' && secondId && <Button size="sm" onClick={() => onOpenNote(secondId)}>{t('lecture.open_editor')}</Button>}
    </div>
    {visible && kind === 'paper' && paperId && <PdfReadingPane key={paperId} initialPage={paperId === initialPaper ? initialPage : undefined} {...{ projectId, paperId, noteId, root, readOnly, onInsert, visible }} />}
    {visible && kind === 'note' && secondId && second.data && !second.data.deletedAt && body.data?.state === 'ok' &&
      <div className={styles.studyNote}><NoteDocument readOnly projectId={projectId} noteId={secondId} value={body.data.markdown}>
        <MarkdownPreview markdown={body.data.markdown}
        noteFilePath={second.data.filePath} workspaceRoot={root} /></NoteDocument></div>}
    {kind === 'note' && secondId && (body.error || body.data?.state === 'missing' || second.data?.deletedAt) &&
      <Banner tone="warning">{t('pages.notes.missing_message')}</Banner>}
  </div>
}
