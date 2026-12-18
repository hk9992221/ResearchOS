import { useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from 'react-router-dom'

import type { PaperNoteView } from '@researchos/shared'
import { Banner, Button, EmptyState, ErrorState, Skeleton } from '../../../design/components'
import { useT } from '../../../i18n'
import { routeHref } from '../../../routes'
import { pushToast } from '../../../state/toasts'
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
  const [busy, setBusy] = useState(false)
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
  const readOnly = archived || (!!note && unavailable(note))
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
      if (unavailable(current)) throw new Error(t('pages.paper.banner_save_fail'))
      return current
    }
    setBusy(true)
    try {
      const created = await paperApi.createNote(projectId, paperId).catch(async (cause) => {
        const disk = await paperApi.note(projectId, paperId).catch(() => null)
        if (!disk || unavailable(disk)) throw cause
        return disk
      })
      client.setQueryData(options.queryKey, created)
      return created
    } finally {
      setBusy(false)
    }
  }

  const handle = async (action: 'create' | 'reload' | 'overwrite'): Promise<void> => {
    if (!projectId || busy) return
    setBusy(true)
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
      setBusy(false)
    }
  }

  return { query, note, editor, ensureNote, handle, readOnly, busy, error, open: () => setRequested(true) }
}

export function PdfNote({ projectId, paperId, model, onJump }: {
  projectId: string
  paperId: string
  model: ReturnType<typeof usePdfNote>
  onJump: (page: number, annotation?: string) => void
}): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const { note, query, editor, handle, readOnly, busy, error } = model

  const openReference = (href: string): void => {
    const target = parseRosTarget(href)
    if (target) {
      const { type, id, page, annotation } = target
      const pdf = type === 'paper' && page !== null
      if (pdf && id === paperId) {
        onJump(page, annotation)
        return
      }
      const kind = pdf ? 'pdf' : routeKindForReference(type)
      const path = kind && routeHref(kind, { projectId, entityId: id })
      if (path) {
        const params = new URLSearchParams()
        if (pdf) {
          params.set('page', String(page))
          if (annotation) params.set('annotation', annotation)
        }
        navigate(pdf ? path + '?' + params : path)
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
          <Button size="sm" disabled={readOnly || busy} onClick={() => void handle('create')}>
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
            <Button size="sm" variant="secondary" disabled={disabled} onClick={() => void handle('reload')}>
              {t('pages.paper.btn_reload')}
            </Button>
            <Button size="sm" variant="danger" disabled={disabled} onClick={() => void handle('overwrite')}>
              {t('pages.paper.btn_overwrite')}
            </Button>
          </div>
        </Banner>
      )}
      {(editor.error || error) && <Banner tone="danger">{editor.error ?? error}</Banner>}
      <div className={styles.pdfEditor}>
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
      </div>
      <div className={styles.pdfSave}>
        <span className={styles.saveState} role="status">{t('pages.notes.state_' + editor.state)}</span>
        <NoteHistory editor={editor} readOnly={disabled} />
        <Button
          size="sm"
          variant="secondary"
          disabled={disabled || editor.state === 'saved' || editor.state === 'saving' || !!editor.conflict}
          onClick={() => void editor.flush()}
        >
          {t('pages.paper.btn_save_note')}
        </Button>
      </div>
    </div>
  )
}
