import { useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from 'react-router-dom'

import type { PaperNoteView } from '@researchos/shared'
import { Badge, Banner, Button, EmptyState, ErrorState, Skeleton } from '../../../design/components'
import { useT } from '../../../i18n'
import { routeHref } from '../../../routes'
import { hasPaperLocation, paperLocationHref, type PaperLocation } from '../../../lib/paper-location'
import { pushToast } from '../../../state/toasts'
import { useHtmlEnabled } from '../../html/DocumentBody'
import { NoteDocument } from '../../notes/NoteDocument'
import { htmlSource, isUnknownPage } from '@researchos/shared'
import { MarkdownEditor } from '../../notes/MarkdownEditor'
import { NoteHistory } from '../../notes/NoteHistory'
import { parseRosTarget, routeKindForReference } from '../../notes/reference'
import { useBodyEditor } from '../../notes/useBodyEditor'
import { paperApi } from '../api'
import styles from '../paper.module.css'

function unavailable(note: PaperNoteView): boolean {
  return note.note.deletedAt !== null || note.note.fileState === 'missing' || !note.bodyHash
}

// The reader owns this writer while the sidebar is hidden or showing highlights.
// An excerpt and a user's edit must never write the same file independently.
export function usePdfNote(projectId: string | null, paperId: string, archived: boolean) {
  const t = useT()
  const client = useQueryClient()
  const [requested, setRequested] = useState(false)
  const [busyAction, setBusyAction] = useState<'create' | 'reload' | 'overwrite' | null>(null)
  const busy = busyAction !== null
  const [error, setError] = useState<string | null>(null)
  const options = {
    queryKey: ['literature', projectId ?? 'none', 'paperNote', paperId] as const,
    queryFn: () => paperApi.note(projectId as string, paperId)
  }
  const query = useQuery({
    ...options,
    enabled: requested && projectId !== null && paperId !== ''
  })
  const note = requested ? query.data : undefined
  const enabled = useHtmlEnabled()
  const locked = (value:string) => isUnknownPage(value) || (!enabled && htmlSource(value) !== null)
  const readOnly = archived || (!!note && (unavailable(note) || locked(note.bodyMd)))
  const editor = useBodyEditor({
    projectId,
    paperId,
    noteId: note?.note.id,
    title: note?.note.title,
    readOnly,
    markdown: note?.bodyMd,
    hash: note?.bodyHash,
    save: async (markdown, baseHash) => {
      if (!projectId || !baseHash) throw new Error(t('pages.paper.banner_save_fail'))
      try {
        return await paperApi.saveBody(projectId, paperId, markdown, baseHash)
      } catch (cause) {
        // IPC can fail after a successful write. Never retry it with a stale token.
        const disk = await paperApi.note(projectId, paperId).catch(() => null)
        if (disk?.bodyMd !== markdown || !disk.bodyHash || unavailable(disk)) throw cause
        return { fileHash: disk.bodyHash, savedAt: disk.note.updatedAt }
      }
    }
  })

  const ensureNote = async (): Promise<PaperNoteView> => {
    if (!projectId || archived) throw new Error(t('pages.paper.banner_create_fail'))
    const current = await client.fetchQuery(options)
    if (current !== null) {
      if (unavailable(current) || locked(current.bodyMd)) throw new Error(t('pages.paper.banner_save_fail'))
      return current
    }
    setBusyAction('create')
    try {
      const created = await paperApi.createNote(projectId, paperId).catch(async (cause) => {
        const disk = await paperApi.note(projectId, paperId).catch(() => null)
        if (!disk || unavailable(disk)) throw cause
        return disk
      })
      client.setQueryData(options.queryKey, created)
      return created
    } finally {
      setBusyAction(null)
    }
  }

  const handle = async (action: 'create' | 'reload' | 'overwrite'): Promise<void> => {
    if (!projectId || busy) return
    if (action !== 'create') setBusyAction(action)
    setError(null)
    try {
      if (action === 'create') {
        await ensureNote()
        return
      }
      const fresh = await paperApi.note(projectId, paperId)
      if (!fresh?.bodyHash || fresh.note.id !== note?.note.id || unavailable(fresh)) {
        throw new Error(t('pages.paper.banner_save_fail'))
      }
      if (action === 'overwrite') {
        await editor.overwrite(fresh.bodyHash)
      } else {
        editor.acceptDisk(fresh.bodyMd, fresh.bodyHash)
        client.setQueryData(options.queryKey, fresh)
      }
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusyAction(null)
    }
  }

  return { query, note, editor, ensureNote, handle, readOnly, busy, busyAction, error, open: () => setRequested(true) }
}

export function PdfNote({ projectId, paperId, model, onJump }: {
  projectId: string
  paperId: string
  model: ReturnType<typeof usePdfNote>
  onJump: (page: number, annotation?: string, location?: PaperLocation) => void
}): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const { note, query, editor, handle, readOnly, busy, busyAction, error } = model

  const openReference = (href: string): void => {
    const target = parseRosTarget(href)
    if (target) {
      const { type, id, page, annotation } = target
      const pdf = type === 'paper' && hasPaperLocation(target)
      if (pdf && id === paperId) {
        onJump(page ?? 1, annotation, target)
        return
      }
      const kind = routeKindForReference(type)
      const path = pdf ? paperLocationHref(projectId, id, target) : kind && routeHref(kind, { projectId, entityId: id })
      if (path) {
        navigate(path)
        return
      }
    }
    pushToast({ tone: 'error', title: t('pages.notes.toast_link_missing') })
  }

  if (query.isError && !note) {
    return (
      <ErrorState
        title={t('pages.paper.banner_problem')}
        message={query.error.message}
        onRetry={() => void query.refetch()}
        retryLabel={t('pages.literature.btn_retry')}
      />
    )
  }
  if (note === null) {
    return (
      <EmptyState
        title={t('pages.paper.note_missing_title')}
        description={error ?? undefined}
        action={
          <Button
            size="sm"
            variant="primary"
            loading={busy}
            disabled={readOnly || busy}
            onClick={() => void handle('create')}
          >
            {t('pages.paper.note_create')}
          </Button>
        }
      />
    )
  }
  if (!note || !editor.ready) return <Skeleton rows={5} />
  const disabled = busy || readOnly
  return (
    <div className={styles.pdfNote}>
      {unavailable(note) && (
        <Banner tone="warning" title={note.note.deletedAt !== null
          ? t('pages.paper.note_deleted_title')
          : t('pages.notes.missing_title')} />
      )}
      {editor.conflict && (
        <Banner tone="warning" title={t('pages.paper.conflict_title')}>
          <div className={styles.conflictActions}>
            <Button
              size="sm"
              variant="secondary"
              loading={busyAction === 'reload'}
              disabled={disabled}
              onClick={() => void handle('reload')}
            >
              {t('pages.paper.btn_reload')}
            </Button>
            <Button
              size="sm"
              variant="danger"
              loading={busyAction === 'overwrite'}
              disabled={disabled}
              onClick={() => void handle('overwrite')}
            >
              {t('pages.paper.btn_overwrite')}
            </Button>
          </div>
        </Banner>
      )}
      {(editor.error || error) && <Banner tone="danger">{editor.error ?? error}</Banner>}
      <div className={styles.pdfEditor}>
        <NoteDocument projectId={projectId} noteId={note.note.id} value={editor.text} readOnly={disabled}
          onChange={editor.change} onEditingChange={editor.setEditing} onSave={editor.flush} onOpenReference={openReference}>
        <MarkdownEditor
          key={note.note.id}
          value={editor.text}
          onCursor={editor.rememberCursor}
          projectId={projectId}
          readOnly={disabled}
          onChange={(value) => { if (!disabled) editor.change(value) }}
          onSave={() => { if (!disabled) void editor.flush() }}
          onOpenReference={openReference}
        />
        </NoteDocument>
      </div>
      <div className={styles.pdfSave}>
        <span role="status">
          <Badge
            tone={
              editor.state === 'saved'
                ? 'success'
                : editor.state === 'unsaved'
                  ? 'warning'
                  : editor.state === 'saving'
                    ? 'neutral'
                    : 'danger'
            }
          >
            {t('pages.notes.state_' + editor.state)}
          </Badge>
        </span>
        <NoteHistory editor={editor} readOnly={disabled} />
        <Button
          size="sm"
          variant="secondary"
          loading={editor.state === 'saving'}
          disabled={disabled || editor.state === 'saved' || editor.state === 'saving' || !!editor.conflict}
          onClick={() => void editor.flush()}
        >
          {t('pages.paper.btn_save_note')}
        </Button>
      </div>
    </div>
  )
}
