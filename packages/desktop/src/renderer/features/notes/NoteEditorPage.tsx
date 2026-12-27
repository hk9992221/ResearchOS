import { appendPage, htmlAttribute, htmlQuote, htmlSource, isUnknownPage } from '@researchos/shared'
import { useHtmlEnabled, withinLimit } from '../html/DocumentBody'
import { NoteDocument } from './NoteDocument'
import { pushToast } from '../../state/toasts'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useLocation, useNavigate, useSearchParams } from 'react-router-dom'

import type { AttachmentInfo, DbRecord } from '@researchos/shared'

import {
  Banner,
  Button,
  EmptyState,
  ErrorState,
  IconButton,
  Modal,
  Skeleton,
  TextInput,
  Tabs
} from '../../design/components'
import { useCurrentProject } from '../../app/useCurrentProject'
import { iconFor } from '../../app/icons'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { queryKeys } from '../../lib/query'
import { routeHref } from '../../routes'
import { useBodyEditor } from './useBodyEditor'
import { NoteHistory } from './NoteHistory'
import { WritingDialog } from '../writing/WritingDialog'
import { MarkdownEditor, type MarkdownEditorControls } from './MarkdownEditor'
import { CourseDatabaseDialog } from './CourseDatabaseDialog'
import { NoteReadingPane } from './NoteReadingPane'
import { QuestionDialog } from './QuestionDialog'
import { StudySplit } from './StudySplit'
import { lectureInfo } from './note-templates'
import { MarkdownPreview } from './MarkdownPreview'
import { notesApi } from './notes-api'
import { parseRosTarget, routeKindForReference } from './reference'
import { paperLocationHref, hasPaperLocation } from '../../lib/paper-location'
import styles from './notes.module.css'

export interface NoteEditorPageProps {
  readonly projectId?: string
  readonly entityId?: string
}

type EditorMode = 'source' | 'split' | 'preview'

const MODE_LABEL: Readonly<Record<EditorMode, string>> = {
  source: 'pages.notes.mode_source',
  split: 'pages.notes.mode_split',
  preview: 'pages.notes.mode_preview'
}

/** Note editor: metadata, Markdown source/preview, debounced hash-checked saves. */
export default function NoteEditorPage({
  projectId: routeProjectId,
  entityId
}: NoteEditorPageProps): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const queryClient = useQueryClient()
  const current = useCurrentProject()
  const projectId = routeProjectId ?? current.projectId
  const noteId = entityId ?? ''

  const [mode, setMode] = useState<EditorMode>('split')
  const [writing, setWriting] = useState<{ hash: string; markdown: string } | null>(null)
  const { key: locationKey, state: navigationState } = useLocation()
  const [params, setParams] = useSearchParams()
  const jump = useMemo(() => {
    const query = (navigationState as { searchQuery?: string } | null)?.searchQuery ?? params.get('q') ?? ''
    if (!query && !params.has('heading') && !params.has('offset') && !params.has('annotation') && !params.has('cursor') && !params.has('block')) return undefined
    return { query, heading: params.get('heading') ?? '',
      annotation: params.get('annotation') ?? undefined,
      block: params.get('block') ?? undefined,
      cursor: params.has('cursor') ? Number(params.get('cursor')) : undefined,
      offset: params.has('offset') ? Number(params.get('offset')) : undefined }
  }, [params, locationKey, navigationState])
  useEffect(() => {
    if (jump) setMode((current) => current === 'preview' ? 'split' : current)
  }, [jump])
  const [conflictBusy, setConflictBusy] = useState(false)
  const [studyOpen, setStudyOpen] = useState(false)
  const [courseOpen, setCourseOpen] = useState(false)
  const [question, setQuestion] = useState<{ text: string; offset: number } | null>(null)
  const editorControls = useRef<MarkdownEditorControls | null>(null)
  const [title, setTitle] = useState('')
  const [description, setDescription] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const [promoteOpen, setPromoteOpen] = useState(false)
  const [promoteDatabaseId, setPromoteDatabaseId] = useState('')
  const [tagsOpen, setTagsOpen] = useState(false)
  const [tagDraft, setTagDraft] = useState('')
  const [detachOpen, setDetachOpen] = useState(false)
  const loadedNoteRef = useRef<string | null>(null)
  const studyPaper = params.get('studyPaper') || undefined
  const studyNote = params.get('studyNote') || undefined
  const studyPage = Math.max(1, Number(params.get('page')) || 1)
  useEffect(() => {
    setStudyOpen(!!(studyPaper || studyNote))
    setCourseOpen(false)
    setQuestion(null)
  }, [projectId, noteId, studyPaper, studyNote, studyPage])

  const noteQuery = useQuery({
    queryKey: queryKeys.notes.detail(projectId ?? 'none', noteId),
    queryFn: () => notesApi.get(projectId ?? '', noteId),
    enabled: projectId !== null && noteId !== ''
  })
  const bodyQuery = useQuery({
    queryKey: ['notes', projectId ?? 'none', 'body', noteId],
    queryFn: () => notesApi.body(projectId ?? '', noteId),
    enabled: projectId !== null && noteId !== ''
  })
  const note = noteQuery.data ?? null
  const lecture = lectureInfo(note)
  const body = bodyQuery.data ?? null
  const archived = current.archived
  const deleted = note?.deletedAt !== null && note?.deletedAt !== undefined
  const missing = body?.state === 'missing' || note?.fileState === 'missing'
  const readOnly = archived || deleted || missing
  const editor = useBodyEditor({
    projectId,
    noteId: note === null ? undefined : body?.noteId,
    paperId: note?.paperId,
    title: note?.title,
    readOnly,
    markdown: body?.markdown,
    hash: body?.hash
  })
  const { text: markdown, state: saveState, conflict, flush } = editor

  const htmlEnabled = useHtmlEnabled()
  const isPage = htmlSource(markdown) !== null || isUnknownPage(markdown)
  const bodyLocked = readOnly || !editor.ready || isUnknownPage(markdown) || (isPage && !htmlEnabled)
  const latestBody = useRef({ markdown, noteId, bodyLocked })
  latestBody.current = { markdown, noteId, bodyLocked }

  const linksQuery = useQuery({
    queryKey: ['notes', projectId ?? 'none', 'links', noteId],
    queryFn: () => notesApi.outbound(projectId ?? '', noteId),
    enabled: projectId !== null && noteId !== ''
  })
  const attachmentsQuery = useQuery({
    queryKey: ['notes', projectId ?? 'none', 'attachments', noteId],
    queryFn: () => notesApi.attachments(projectId ?? '', noteId),
    enabled: projectId !== null && noteId !== ''
  })
  const databasesQuery = useQuery({
    queryKey: ['notes', projectId ?? 'none', 'databases'],
    queryFn: () => notesApi.databases(projectId ?? ''),
    enabled: projectId !== null && promoteOpen
  })
  const workspaceQuery = useQuery({
    queryKey: queryKeys.workspace.status(),
    queryFn: () => ipc.invoke('workspace.status')
  })
  const tagsQuery = useQuery({
    queryKey: ['notes', projectId ?? 'none', 'tags'],
    queryFn: () => notesApi.listTags(projectId ?? ''),
    enabled: projectId !== null && tagsOpen,
    retry: 0
  })

  useEffect(() => {
    if (note === null) return
    if (loadedNoteRef.current === note.id) return
    loadedNoteRef.current = note.id
    setTitle(note.title)
    setDescription(note.description)
  }, [note])

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent): void => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
        event.preventDefault()
        void flush()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [flush])

  const leaveFor = useCallback(async (path: string | number) => {
    if (!readOnly && editor.ready && !await flush()) {
      pushToast({ tone: 'warning', title: t('lecture.save_first') })
      return
    }
    if (typeof path === 'number') navigate(path)
    else navigate(path)
  }, [readOnly, editor.ready, flush, navigate, t])

  const openEntity = useCallback(
    (type: string, id: string): void => {
      const kind = routeKindForReference(type)
      const path =
        kind === null ? undefined : routeHref(kind, { projectId: projectId ?? undefined, entityId: id })
      if (path === undefined) {
        pushToast({ tone: 'warning', title: t('pages.notes.toast_link_missing') })
        return
      }
      void leaveFor(path)
    },
    [leaveFor, projectId, t]
  )

  const openReference = useCallback(
    (href: string) => {
      const target = parseRosTarget(href)
      if (target === null) {
        pushToast({ tone: 'warning', title: t('pages.notes.toast_link_missing') })
        return
      }
      if (target.type === 'note' && projectId !== null && (target.block || target.heading || target.textQuery || target.textOffset !== undefined)) {
        const location = new URLSearchParams()
        if (target.block) location.set('block', target.block)
        if (target.heading) location.set('heading', target.heading)
        if (target.textQuery) location.set('q', target.textQuery)
        if (target.textOffset !== undefined) location.set('offset', String(target.textOffset))
        if (target.id === noteId) {
          setParams(location)
          return
        }
        const path = routeHref('note', { projectId, entityId: target.id })
        if (path) { void leaveFor(path + '?' + location.toString()); return }
      }
      if (target.type === 'paper' && hasPaperLocation(target) && projectId !== null) {
        const pdf = paperLocationHref(projectId, target.id, target)
        if (pdf !== undefined) {
          void leaveFor(pdf)
          return
        }
      }
      openEntity(target.type, target.id)
    },
    [leaveFor, openEntity, projectId, noteId, setParams, t]
  )

  const refreshNote = async (): Promise<void> => {
    await queryClient.invalidateQueries({ queryKey: queryKeys.notes.all(projectId ?? '') })
  }

  const refreshMetadata = async (): Promise<void> => {
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: queryKeys.notes.detail(projectId ?? '', noteId) }),
      queryClient.invalidateQueries({ queryKey: ['notes', projectId, 'body', noteId] })
    ])
  }

  const saveMeta = async (patch: { title?: string; description?: string }): Promise<void> => {
    if (note === null || projectId === null || readOnly) return
    try {
      const updated = await notesApi.updateMeta(projectId, note.id, patch, note.updatedAt)
      setTitle(updated.title)
      setDescription(updated.description)
      await refreshMetadata()
      pushToast({ tone: 'success', title: t('pages.notes.toast_meta_saved') })
    } catch (cause) {
      setError(cause)
    }
  }

  const acceptDisk = async (): Promise<void> => {
    if (projectId === null) return
    setConflictBusy(true)
    try {
      const fresh = await notesApi.body(projectId, noteId)
      editor.acceptDisk(fresh.markdown, fresh.hash)
      queryClient.setQueryData(['notes', projectId, 'body', noteId], fresh)
    } catch (cause) {
      setError(cause)
    } finally {
      setConflictBusy(false)
    }
  }

  const overwrite = async (): Promise<void> => {
    if (conflict === null) return
    setConflictBusy(true)
    try {
      await editor.overwrite()
    } catch (cause) {
      setError(cause)
    } finally {
      setConflictBusy(false)
    }
  }

  const insertImage = async (): Promise<void> => {
    if (projectId === null) return
    setBusy(true)
    try {
      const picked = await ipc.invoke('app.pickFile', {
        title: t('pages.notes.image_insert'),
        filters: [{ name: 'Images', extensions: isPage ? ['png','jpg','jpeg','webp','gif'] : ['png', 'jpg', 'jpeg', 'webp', 'svg'] }]
      })
      if (picked.canceled || picked.paths.length === 0) return
      const attachment = await notesApi.addAttachment(projectId, noteId, picked.paths[0] ?? '')
      const path = `../attachments/${noteId}/${attachment.fileName}`
      const image = `\n![${attachment.fileName}](${path})\n`
      await queryClient.invalidateQueries({
        queryKey: ['notes', projectId, 'attachments', noteId]
      })
      const latest = latestBody.current
      if (latest.noteId !== noteId || latest.bodyLocked) return
      const next = htmlSource(latest.markdown) === null ? latest.markdown + image :
        appendPage(latest.markdown, '<img src="' + htmlAttribute(path) + '" alt="' + htmlAttribute(attachment.fileName) + '">')
      if (!withinLimit(next)) throw Error(t('html.note_limit'))
      editor.change(next)
    } catch (cause) {
      setError(cause)
    } finally {
      setBusy(false)
    }
  }

  const uploadAttachment = async (): Promise<void> => {
    if (projectId === null) return
    setBusy(true)
    try {
      const picked = await ipc.invoke('app.pickFile', {
        title: t('pages.notes.attach_add')
      })
      if (picked.canceled || picked.paths.length === 0) return
      await notesApi.addAttachment(projectId, noteId, picked.paths[0] ?? '')
      await queryClient.invalidateQueries({
        queryKey: ['notes', projectId, 'attachments', noteId]
      })
    } catch (cause) {
      setError(cause)
    } finally {
      setBusy(false)
    }
  }

  const addTags = async (): Promise<void> => {
    if (projectId === null) return
    const names = tagDraft
      .split(',')
      .map((entry) => entry.trim())
      .filter((entry) => entry !== '')
    if (names.length === 0) return
    setBusy(true)
    try {
      await notesApi.addTags(projectId, noteId, names)
      await refreshMetadata()
      setTagDraft('')
      setTagsOpen(false)
      pushToast({ tone: 'success', title: t('pages.notes.toast_tags_saved') })
    } catch (cause) {
      setError(cause)
    } finally {
      setBusy(false)
    }
  }

  const removeTags = async (): Promise<void> => {
    if (projectId === null) return
    const names = tagDraft
      .split(',')
      .map((entry) => entry.trim())
      .filter((entry) => entry !== '')
    if (names.length === 0) return
    setBusy(true)
    try {
      await notesApi.removeTags(projectId, noteId, names)
      await refreshMetadata()
      setTagDraft('')
      setTagsOpen(false)
      pushToast({ tone: 'success', title: t('pages.notes.toast_tags_saved') })
    } catch (cause) {
      setError(cause)
    } finally {
      setBusy(false)
    }
  }

  const promote = async (): Promise<void> => {
    if (projectId === null || promoteDatabaseId === '') return
    setBusy(true)
    setError(null)
    try {
      await notesApi.promote(projectId, noteId, promoteDatabaseId)
      setPromoteOpen(false)
      pushToast({ tone: 'success', title: t('pages.notes.toast_promoted') })
      await refreshNote()
    } catch (cause) {
      setError(cause)
    } finally {
      setBusy(false)
    }
  }

  const detach = async (): Promise<void> => {
    if (projectId === null) return
    setBusy(true)
    setError(null)
    try {
      const record = await findRecordForNote(projectId, noteId)
      if (record === null) {
        pushToast({ tone: 'warning', title: t('pages.notes.detach_missing') })
        setDetachOpen(false)
        return
      }
      await notesApi.detach(projectId, record.id)
      setDetachOpen(false)
      pushToast({ tone: 'success', title: t('pages.notes.toast_detached') })
      await refreshNote()
    } catch (cause) {
      setError(cause)
    } finally {
      setBusy(false)
    }
  }

  const toggleReviewed = async () => {
    if (!projectId || !lecture || readOnly) return
    setBusy(true)
    try {
      if (!await flush()) throw Error(t('lecture.save_first'))
      const latest = await notesApi.get(projectId, noteId)
      const info = lectureInfo(latest)
      if (!info) throw Error(t('lecture.save_first'))
      await notesApi.updateMeta(projectId, noteId, { lecture: { ...info, reviewed: !info.reviewed } }, latest.updatedAt)
      await refreshNote()
    } catch (cause) {
      setError(cause)
    } finally { setBusy(false) }
  }

  const copyBlock = async () => {
    const href = editorControls.current?.blockLink(noteId)
    if (!href) { pushToast({ tone: 'warning', title: t('lecture.select_block') }); return }
    try {
      await navigator.clipboard.writeText(href)
      pushToast({ tone: 'success', title: t('lecture.block_copied') })
    } catch (cause) { setError(cause) }
  }

  const openQuestion = () => {
    const selection = editorControls.current?.selected()
    if (!selection?.text.trim()) { pushToast({ tone: 'warning', title: t('lecture.select_question') }); return }
    setQuestion(selection)
  }

  if (projectId === null || noteId === '') {
    return <EmptyState title={t('pages.notes.needs_project_title')} description={t('pages.notes.needs_project_reason')} />
  }
  if (noteQuery.isPending || bodyQuery.isPending) return <Skeleton rows={8} />
  if (noteQuery.isError) {
    return (
      <ErrorState
        title={t('pages.notes.banner_problem')}
        message={noteQuery.error.message}
        onRetry={() => void noteQuery.refetch()}
        retryLabel={t('shell.overview.error_retry')}
      />
    )
  }
  if (bodyQuery.isError) {
    return (
      <ErrorState
        title={t('pages.notes.missing_title')}
        message={bodyQuery.error.message}
        onRetry={() => void bodyQuery.refetch()}
        retryLabel={t('shell.overview.error_retry')}
      />
    )
  }
  if (note === null) {
    return <EmptyState title={t('pages.notes.not_found_title')} description={t('pages.notes.not_found_reason')} />
  }
  if (!editor.ready && !editor.error) return <Skeleton rows={8} />

  const unresolved = new Set(
    (linksQuery.data ?? []).filter((link) => !link.resolved).map((link) => link.href)
  )
  const heading = note.title === '' ? t('pages.notes.untitled') : note.title
  const statusKey =
    saveState === 'saving'
      ? 'pages.notes.state_saving'
      : saveState === 'unsaved'
        ? 'pages.notes.state_unsaved'
        : saveState === 'conflict'
          ? 'pages.notes.state_conflict'
          : saveState === 'error'
            ? 'pages.notes.state_error'
            : 'pages.notes.state_saved'

  return (
    <div className={styles.editorPage}>
      <header className={styles.editorHeader}>
        <div className={styles.editorHeading}>
          <Button variant="ghost" size="sm" icon={iconFor('back')} onClick={() => void leaveFor(-1)}>
            {t('pages.notes.btn_back')}
          </Button>
          <input
            className={styles.titleInput}
            aria-label={t('pages.notes.field_note_title')}
            value={title}
            readOnly={readOnly}
            onChange={(event) => setTitle(event.target.value)}
            onBlur={() => {
              if (!readOnly && title !== note.title) void saveMeta({ title })
            }}
            onKeyDown={(event) => {
              if (event.key === 'Enter') event.currentTarget.blur()
            }}
          />
          <span className={styles.saveState} data-state={saveState}>
            {t(statusKey)}
          </span>
        </div>
        <div className={styles.editorActions} role="toolbar" aria-label={t('pages.notes.editor_title')}>
          {!isPage && <Tabs
            label={t('pages.notes.mode_label')}
            items={(['source', 'split', 'preview'] as const).map((id) => ({ id, label: t(MODE_LABEL[id]) }))}
            value={mode}
            onChange={(id) => setMode(id as EditorMode)}
          />}
          <Button variant="ghost" size="sm" icon={iconFor('fileText')} disabled={bodyLocked || busy} onClick={() => void insertImage()}>
            {t('pages.notes.image_insert')}
          </Button>
          <NoteHistory editor={editor} readOnly={bodyLocked} />
          {!isPage && <Button variant="ghost" size="sm" disabled={missing} onClick={async () => {
            try {
              if (!readOnly && !(await flush())) throw new Error(t('writing.unsaved'))
              const current = await notesApi.body(projectId, noteId)
              setWriting({ hash: current.hash, markdown: current.markdown })
            } catch (cause) { setError(cause) }
          }}>{t('writing.title')}</Button>}
          <Button variant="ghost" size="sm" aria-pressed={studyOpen} onClick={() => { setStudyOpen(value => !value); if (!studyOpen) setMode('source') }}>
            {t(studyOpen ? 'lecture.close_pane' : 'lecture.second_pane')}
          </Button>
          {!isPage && <><Button variant="ghost" size="sm" disabled={readOnly} onClick={() => void copyBlock()}>{t('lecture.copy_block')}</Button>
          <Button variant="ghost" size="sm" disabled={readOnly} onClick={openQuestion}>{t('lecture.convert_question')}</Button></>}
          {lecture && <>
            <Button variant="ghost" size="sm" disabled={readOnly || busy} onClick={() => setCourseOpen(true)}>{t('lecture.course_database')}</Button>
            <Button variant="ghost" size="sm" disabled={readOnly || busy} onClick={() => void toggleReviewed()}>{t(lecture.reviewed ? 'lecture.review_pending' : 'lecture.review_done')}</Button>
          </>}
          <Button variant="ghost" size="sm" disabled={readOnly} onClick={() => setTagsOpen(true)}>
            {t('pages.notes.tags_title')}
          </Button>
          <Button variant="ghost" size="sm" disabled={readOnly} onClick={() => setPromoteOpen(true)}>
            {t('pages.notes.menu_promote')}
          </Button>
          <Button variant="ghost" size="sm" disabled={readOnly} onClick={() => setDetachOpen(true)}>
            {t('pages.notes.detach')}
          </Button>
        </div>
      </header>

      {writing && <WritingDialog projectId={projectId} noteId={noteId} baseHash={writing.hash} markdown={writing.markdown} onClose={() => setWriting(null)} />}
      {archived && <Banner tone="warning" title={t('pages.notes.readonly_message')} />}
      {deleted && (
        <Banner tone="warning" title={t('pages.notes.deleted_title')}>
          {t('pages.notes.deleted_message')}
        </Banner>
      )}
      {missing && <Banner tone="warning" title={t('pages.notes.missing_title')}>{t('pages.notes.missing_message')}</Banner>}
      {(error !== null || editor.error !== null) && (
        <Banner tone="danger" title={t('pages.notes.banner_problem')}>
          {editor.error ?? (error instanceof Error ? error.message : String(error))}
        </Banner>
      )}

      <div className={styles.metaRow}>
        <TextInput
          label={t('pages.notes.field_note_description')}
          value={description}
          readOnly={readOnly}
          onChange={setDescription}
          onBlur={() => {
            if (!readOnly && description !== note.description) void saveMeta({ description })
          }}
        />
      </div>

      <StudySplit open={studyOpen} storageKey={'researchos.study.width:' + JSON.stringify([workspaceQuery.data?.root, projectId])}
        primary={<NoteDocument projectId={projectId} noteId={noteId} value={markdown} readOnly={bodyLocked}
          onChange={editor.change} onEditingChange={editor.setEditing} onSave={flush} query={jump?.query || jump?.heading} onOpenReference={openReference}>
        <div className={styles.editorBody} data-mode={studyOpen ? 'source' : mode}>
        {(studyOpen || mode !== 'preview') && (
          <div className={styles.editorPane}>
            <MarkdownEditor
              key={noteId}
              controls={editorControls}
              onLocationExpired={() => pushToast({ tone: 'warning', title: t('lecture.block_expired') })}
              jump={jump}
              onCursor={editor.rememberCursor}
              onDismissJump={() => {
                const next = new URLSearchParams(params)
                for (const key of ['q', 'offset', 'heading', 'annotation', 'cursor', 'block']) next.delete(key)
                setParams(next, { replace: true })
              }}
              value={markdown}
              projectId={projectId}
              readOnly={readOnly || !editor.ready}
              onChange={(next) => { if (!readOnly && editor.ready) editor.change(next) }}
              onSave={() => void flush()}
              onOpenReference={openReference}
            />
          </div>
        )}
        {!studyOpen && mode !== 'source' && (
          <div className={styles.previewPane}>
            <MarkdownPreview
              markdown={markdown}
              noteFilePath={note.filePath}
              workspaceRoot={workspaceQuery.data?.root}
              unresolved={unresolved}
              onOpenReference={openReference}
            />
          </div>
        )}
      </div></NoteDocument>} secondary={<NoteReadingPane key={JSON.stringify([noteId,studyPaper,studyNote,studyPage])} projectId={projectId} noteId={noteId}
        initialPaper={studyPaper} initialNote={studyNote} initialPage={studyPaper && params.has('page') ? studyPage : undefined}
        root={workspaceQuery.data?.root ?? null} handoutPaperId={lecture?.handoutPaperId} visible={studyOpen}
        readOnly={bodyLocked} onInsert={(value, quote, href, label) => {
          const latest = latestBody.current
          if (latest.bodyLocked || latest.noteId !== noteId) return false
          if (htmlSource(latest.markdown) === null) return editorControls.current?.insert(value) ?? false
          const next = appendPage(latest.markdown, htmlQuote(quote, href, label))
          if (!withinLimit(next)) throw Error(t('html.note_limit'))
          editor.change(next)
          return true
        }}
        onOpenNote={id => { const href = routeHref('note', { projectId, entityId: id }); if (href) void leaveFor(href) }} />} />

      {lecture && courseOpen && <CourseDatabaseDialog projectId={projectId} root={workspaceQuery.data?.root ?? null}
        note={note} info={lecture} flush={flush} onClose={() => setCourseOpen(false)} />}
      {question && <QuestionDialog projectId={projectId} noteId={noteId} source={question} flush={flush}
        onClose={() => { setQuestion(null); requestAnimationFrame(() => editorControls.current?.focus()) }} />}
      <aside className={styles.sidePanels}>
        <section className={styles.sidePanel}>
          <h2 className={styles.sideTitle}>{t('pages.notes.links')}</h2>
          {linksQuery.isError ? (
            <p className={styles.warnText}>{linksQuery.error.message}</p>
          ) : (linksQuery.data ?? []).length === 0 ? (
            <p className={styles.muted}>{t('pages.notes.links_empty')}</p>
          ) : (
            <ul className={styles.linkList}>
              {(linksQuery.data ?? []).map((link) => (
                <li key={link.href}>
                  {link.resolved ? (
                    <button
                      type="button"
                      className={styles.linkButton}
                      onClick={() => {
                        if (link.href.startsWith('ros://')) {
                          openReference(link.href)
                          return
                        }
                        if (link.type !== null && link.targetId !== null) {
                          openEntity(link.type, link.targetId)
                          return
                        }
                        openReference(link.href)
                      }}
                    >
                      {link.href}
                    </button>
                  ) : (
                    <span className={styles.deletedRef} title={link.href}>
                      {link.href} — {t('pages.notes.link_unresolved')}
                    </span>
                  )}
                </li>
              ))}
            </ul>
          )}
        </section>
        <section className={styles.sidePanel}>
          <div className={styles.sideHead}>
            <h2 className={styles.sideTitle}>{t('pages.notes.attachments')}</h2>
            {!readOnly && (
              <Button variant="ghost" size="sm" disabled={busy} onClick={() => void uploadAttachment()}>
                {t('pages.notes.attach_add')}
              </Button>
            )}
          </div>
          {attachmentsQuery.isError ? (
            <p className={styles.warnText}>{attachmentsQuery.error.message}</p>
          ) : (attachmentsQuery.data ?? []).length === 0 ? (
            <p className={styles.muted}>{t('pages.notes.attachments_empty')}</p>
          ) : (
            <ul className={styles.linkList}>
              {(attachmentsQuery.data ?? []).map((attachment: AttachmentInfo) => (
                <li key={attachment.id}>
                  <span>{attachment.fileName}</span>
                  <span className={styles.muted}>{formatBytes(attachment.bytes)}</span>
                </li>
              ))}
            </ul>
          )}
        </section>
      </aside>

      <Modal
        open={conflict !== null}
        title={t('pages.notes.conflict_title')}
        onClose={() => undefined}
        escapeCloses={false}
        footer={
          <>
            <Button variant="secondary" disabled={conflictBusy} onClick={() => void acceptDisk()}>
              {t('pages.notes.btn_accept_disk')}
            </Button>
            <Button variant="danger" disabled={conflictBusy} onClick={() => void overwrite()}>
              {t('pages.notes.btn_overwrite')}
            </Button>
          </>
        }
      >
        <p>{t('pages.notes.conflict_message')}</p>
      </Modal>

      <Modal
        open={promoteOpen}
        title={t('pages.notes.promote_title')}
        onClose={() => setPromoteOpen(false)}
        footer={
          <>
            <Button variant="secondary" onClick={() => setPromoteOpen(false)}>
              {t('pages.notes.btn_cancel')}
            </Button>
            <Button variant="primary" disabled={busy || promoteDatabaseId === ''} onClick={() => void promote()}>
              {t('pages.notes.menu_promote')}
            </Button>
          </>
        }
      >
        <DatabasePicker
          value={promoteDatabaseId}
          options={(databasesQuery.data ?? []).map((database) => ({ value: database.id, label: database.name }))}
          onChange={setPromoteDatabaseId}
        />
      </Modal>

      <Modal
        open={tagsOpen}
        title={t('pages.notes.tags_title')}
        onClose={() => setTagsOpen(false)}
        footer={
          <>
            <Button variant="secondary" onClick={() => setTagsOpen(false)}>
              {t('pages.notes.btn_cancel')}
            </Button>
            <Button variant="ghost" disabled={busy} onClick={() => void removeTags()}>
              {t('pages.notes.tags_remove')}
            </Button>
            <Button variant="primary" disabled={busy} onClick={() => void addTags()}>
              {t('pages.notes.tags_add')}
            </Button>
          </>
        }
      >
        <TextInput
          label={t('pages.notes.tags_input')}
          value={tagDraft}
          onChange={setTagDraft}
          hint={t('pages.notes.tags_hint')}
        />
        {(tagsQuery.data ?? []).length > 0 && (
          <div className={styles.tagRow}>
            {(tagsQuery.data ?? []).map((tag) => (
              <button
                key={tag.id}
                type="button"
                className={styles.tag}
                onClick={() => setTagDraft((current) => (current.trim() === '' ? tag.name : `${current}, ${tag.name}`))}
              >
                {tag.name}
              </button>
            ))}
          </div>
        )}
      </Modal>

      <Modal
        open={detachOpen}
        title={t('pages.notes.detach')}
        onClose={() => setDetachOpen(false)}
        footer={
          <>
            <Button variant="secondary" onClick={() => setDetachOpen(false)}>
              {t('pages.notes.btn_cancel')}
            </Button>
            <Button variant="danger" disabled={busy} onClick={() => void detach()}>
              {t('pages.notes.detach_confirm')}
            </Button>
          </>
        }
      >
        <p>{t('pages.notes.detach_message')}</p>
      </Modal>
    </div>
  )
}

function DatabasePicker({
  value,
  options,
  onChange
}: {
  readonly value: string
  readonly options: ReadonlyArray<{ value: string; label: string }>
  readonly onChange: (value: string) => void
}): JSX.Element {
  if (options.length === 0) {
    return <p />
  }
  return (
    <ul className={styles.pickList}>
      {options.map((option) => (
        <li key={option.value}>
          <button
            type="button"
            className={[styles.pickRow, value === option.value ? styles.pickActive : ''].join(' ')}
            onClick={() => onChange(option.value)}
          >
            {option.label}
          </button>
        </li>
      ))}
    </ul>
  )
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} kB`
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
}

/**
 * findRecordForNote discovers the database record whose page is this note.
 * The notes contract has no reverse lookup, so detach asks each database's
 * records; a note that is not promoted detaches nothing.
 */
async function findRecordForNote(projectId: string, noteId: string): Promise<DbRecord | null> {
  const databases = await notesApi.databases(projectId)
  for (const database of databases) {
    const page = await notesApi.records(projectId, { databaseId: database.id, limit: 500 })
    const found = page.items.find((record) => record.noteId === noteId)
    if (found !== undefined) return found
  }
  return null
}
