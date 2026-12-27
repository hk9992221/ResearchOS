/**
 * The paper page: the Paper Note's six structured fields and its Markdown
 * body, plus the notes and ideas the paper is linked to. The body autosaves
 * after 600 ms with `baseHash`; a conflict shows the shared banner and only an
 * explicit reload (adopt disk) or overwrite (retry with the disk token) moves
 * forward. Structured fields save with `expectedUpdatedAt`.
 */

import { useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from 'react-router-dom'

import {
  EMPTY_PAPER_NOTE_FIELDS,
  AppError,
  AppErrorCode,
  type PaperNoteFields,
  type PaperNoteView
} from '@researchos/shared'

import {
  Badge,
  Banner,
  Button,
  Card,
  EmptyState,
  ErrorState,
  Page,
  PageHeader,
  Skeleton
} from '../../design/components'
import { useCurrentProject } from '../../app/useCurrentProject'
import { NoteDocument } from '../notes/NoteDocument'
import { useT } from '../../i18n'
import { queryKeys } from '../../lib/query'
import { routeHref } from '../../routes'
import { NoteHistory } from '../notes/NoteHistory'
import { Attachments } from './Attachments'
import { paperApi } from './api'
import { paperDisplay } from '../literature/model'
import { useMatrixNavigation } from '../literature/matrix/navigation'
import { useBodyEditor } from '../notes/useBodyEditor'
import styles from './paper.module.css'

const FIELD_KEYS = [
  'summary',
  'problem',
  'method',
  'contribution',
  'limitations',
  'understanding'
] as const

type FieldKey = (typeof FIELD_KEYS)[number]

const FIELD_LABEL: Readonly<Record<FieldKey, string>> = {
  summary: 'pages.paper.field_summary',
  problem: 'pages.paper.field_problem',
  method: 'pages.paper.field_method',
  contribution: 'pages.paper.field_contribution',
  limitations: 'pages.paper.field_limitations',
  understanding: 'pages.paper.field_understanding'
}

interface RelatedProps {
  readonly projectId: string
  readonly paperId: string
}

function RelatedPanel({ projectId, paperId }: RelatedProps): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const contextQuery = useQuery({
    queryKey: ['project', projectId, 'context', 'paper', paperId],
    queryFn: () => paperApi.context(projectId, paperId)
  })

  const open = (kind: 'note' | 'idea', id: string): void => {
    const href = routeHref(kind, { projectId, entityId: id })
    if (href !== undefined) navigate(href)
  }

  if (contextQuery.isPending) return <Skeleton rows={4} />
  if (contextQuery.isError) {
    return (
      <Banner tone="warning" title={t('pages.paper.related_error')}>
        {contextQuery.error instanceof Error ? contextQuery.error.message : undefined}
      </Banner>
    )
  }
  const context = contextQuery.data
  const notes = context.backlinks
  const ideas = context.ideas.filter((idea) => !idea.self)

  return (
    <div className={styles.grid}>
      <section>
        <h3 className={styles.label}>{t('pages.paper.card_related')}</h3>
        {notes.length === 0 ? (
          <p className={styles.muted}>{t('pages.paper.related_notes_empty')}</p>
        ) : (
          <ul className={styles.relatedList}>
            {notes.map((note) => (
              <li key={note.noteId} className={styles.relatedItem}>
                <button
                  type="button"
                  className={styles.relatedButton}
                  onClick={() => open('note', note.noteId)}
                >
                  {note.noteTitle}
                </button>
                <span className={styles.muted}>{note.snippet}</span>
              </li>
            ))}
          </ul>
        )}
      </section>
      <section>
        <h3 className={styles.label}>{t('pages.paper.related_ideas')}</h3>
        {ideas.length === 0 ? (
          <p className={styles.muted}>{t('pages.paper.related_ideas_empty')}</p>
        ) : (
          <ul className={styles.relatedList}>
            {ideas.map((idea) => (
              <li key={idea.id} className={styles.relatedItem}>
                <button
                  type="button"
                  className={styles.relatedButton}
                  onClick={() => open('idea', idea.id)}
                >
                  {idea.title}
                </button>
                <span className={styles.muted}>
                  <Badge tone="neutral">{idea.status}</Badge>
                </span>
              </li>
            ))}
          </ul>
        )}
      </section>
    </div>
  )
}

export default function PaperPage({
  projectId,
  entityId
}: {
  readonly projectId?: string
  readonly entityId?: string
}): JSX.Element {
  const { projectId: currentProjectId, archived } = useCurrentProject()
  const resolvedProjectId = projectId ?? currentProjectId
  const paperId = entityId ?? ''
  return (
    <PaperDetail
      key={`${resolvedProjectId}:${paperId}`}
      resolvedProjectId={resolvedProjectId}
      paperId={paperId}
      archived={archived}
    />
  )
}

function PaperDetail({ resolvedProjectId, paperId, archived }: {
  resolvedProjectId: string | null
  paperId: string
  archived: boolean
}): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const matrix = useMatrixNavigation(resolvedProjectId)
  const queryClient = useQueryClient()

  const paperQuery = useQuery({
    queryKey: queryKeys.literature.paper(resolvedProjectId ?? 'none', paperId),
    queryFn: () => paperApi.get(resolvedProjectId as string, paperId),
    enabled: resolvedProjectId !== null && paperId !== ''
  })

  const noteQuery = useQuery({
    queryKey: ['literature', resolvedProjectId ?? 'none', 'paperNote', paperId],
    queryFn: () => paperApi.note(resolvedProjectId as string, paperId),
    enabled: resolvedProjectId !== null && paperId !== ''
  })

  const [saveError, setSaveError] = useState<string | null>(null)
  const [creating, setCreating] = useState(false)
  const [conflictBusy, setConflictBusy] = useState<'reload' | 'overwrite' | null>(null)
  const note: PaperNoteView | null = noteQuery.data ?? null
  const noteDeleted = note !== null && note.note.deletedAt !== null
  const readonly = archived || noteDeleted
  const editor = useBodyEditor({
    title: note?.note.title,
    readOnly: readonly,
    projectId: resolvedProjectId,
    noteId: note?.note.id,
    paperId,
    markdown: note?.bodyMd,
    hash: note?.bodyHash,
    save: async (markdown, baseHash) => {
      if (resolvedProjectId === null || !baseHash) throw new Error(t('pages.paper.banner_save_fail'))
      return paperApi.saveBody(resolvedProjectId, paperId, markdown, baseHash)
    }
  })
  const structured = useBodyEditor({
    kind: 'fields',
    projectId: resolvedProjectId,
    noteId: note?.note.id,
    paperId,
    title: note?.note.title,
    readOnly: readonly,
    markdown: note ? JSON.stringify(note.fields) : undefined,
    hash: note?.note.updatedAt,
    save: async (value, stamp, original) => {
      if (!resolvedProjectId || !stamp) throw new Error(t('pages.paper.banner_save_fail'))
      const next = JSON.parse(value) as PaperNoteFields
      const write = (version: string) => paperApi.saveFields(resolvedProjectId, paperId, next, version)
      let saved: PaperNoteView
      try {
        saved = await write(stamp)
      } catch (error) {
        // The body can advance updatedAt while the fields are still being edited.
        if (!(error instanceof AppError) || error.code !== AppErrorCode.Conflict || !original) throw error
        const fresh = await paperApi.note(resolvedProjectId, paperId)
        if (fresh?.note.id !== note?.note.id || !fresh || JSON.stringify(fresh.fields) !== original) throw error
        saved = await write(fresh.note.updatedAt)
      }
      queryClient.setQueryData<PaperNoteView | null>(['literature', resolvedProjectId, 'paperNote', paperId], (prev) => {
        if (!prev || prev.note.id !== saved.note.id) return prev
        if (prev.note.updatedAt > saved.note.updatedAt) return { ...prev, fields: saved.fields }
        return saved
      })
      return { fileHash: saved.note.updatedAt, savedAt: saved.note.updatedAt }
    }
  })
  const fields = structured.text ? JSON.parse(structured.text) as PaperNoteFields : EMPTY_PAPER_NOTE_FIELDS
  const fieldsDirty = structured.state !== 'saved'
  const savingFields = structured.state === 'saving'
  const fieldsConflict = structured.conflict !== null
  const bodyDirty = editor.state !== 'saved'
  const savingBody = editor.state === 'saving'
  const hasConflict = fieldsConflict || editor.conflict !== null

  const createNote = async (): Promise<void> => {
    if (resolvedProjectId === null) return
    setCreating(true)
    setSaveError(null)
    try {
      const created = await paperApi.createNote(resolvedProjectId, paperId)
      queryClient.setQueryData(['literature', resolvedProjectId, 'paperNote', paperId], created)
    } catch (cause) {
      setSaveError(cause instanceof Error ? cause.message : t('pages.paper.banner_create_fail'))
    } finally {
      setCreating(false)
    }
  }

  const reloadNote = async (): Promise<void> => {
    setConflictBusy('reload')
    try {
      const fresh = await noteQuery.refetch()
      if (fresh.isError || !fresh.data) {
        setSaveError(fresh.error?.message ?? t('pages.paper.banner_save_fail'))
        return
      }
      if (fieldsConflict) {
        structured.acceptDisk(JSON.stringify(fresh.data.fields), fresh.data.note.updatedAt)
      } else {
        editor.acceptDisk(fresh.data.bodyMd, fresh.data.bodyHash ?? '')
      }
      setSaveError(null)
    } finally {
      setConflictBusy(null)
    }
  }

  const overwrite = async (): Promise<void> => {
    if (resolvedProjectId === null) return
    setConflictBusy('overwrite')
    try {
      const fresh = await paperApi.note(resolvedProjectId, paperId)
      if (fieldsConflict && fresh && fresh.note.id === note?.note.id) {
        await structured.overwrite(fresh.note.updatedAt)
        return
      }
      if (!fresh?.bodyHash) throw new Error(t('pages.paper.banner_save_fail'))
      await editor.overwrite(fresh.bodyHash)
    } catch (cause) {
      setSaveError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setConflictBusy(null)
    }
  }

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
        <PageHeader title={t('pages.paper.title')} />
        <Skeleton rows={8} />
      </Page>
    )
  }

  if (paperQuery.isError) {
    return (
      <Page>
        <ErrorState
          title={t('pages.paper.paper_missing_title')}
          message={paperQuery.error instanceof Error ? paperQuery.error.message : undefined}
          onRetry={() => void paperQuery.refetch()}
          retryLabel={t('pages.literature.btn_retry')}
        />
      </Page>
    )
  }

  const paper = paperQuery.data
  const display = paperDisplay(paper)
  const abstract = paper.metadata?.['abstractNote']
  const citation = [display.authors, display.year === null ? '' : String(display.year), display.venue]
    .filter((part) => part !== '')
    .join(' · ')
  const pdfHref = routeHref('pdf', { projectId: resolvedProjectId, entityId: paperId })

  return (
    <Page>
      <PageHeader
        title={display.title || t('pages.paper.untitled')}
        description={citation === '' ? undefined : citation}
        actions={
          <>
            <Button
              variant="secondary"
              onClick={() => {
                if (matrix.back) return matrix.back()
                const href = routeHref('literature', { projectId: resolvedProjectId })
                if (href !== undefined) navigate(href)
              }}
            >
              {t(matrix.back ? 'matrix.back' : 'pages.paper.btn_back')}
            </Button>
            <Button
              variant="primary"
              disabled={!paper.filePath || paper.fileState === 'missing' || pdfHref === undefined}
              onClick={() => {
                if (pdfHref !== undefined) navigate(pdfHref, { state: matrix.state })
              }}
            >
              {t('pages.paper.btn_open_pdf')}
            </Button>
          </>
        }
      />

      {archived && <Banner tone="warning">{t('pages.literature.archived_banner')}</Banner>}
      {noteDeleted && (
        <Banner tone="warning" title={t('pages.paper.note_deleted_title')}>
          {t('pages.paper.note_deleted_message')}
        </Banner>
      )}
      {hasConflict && (
        <Banner
          tone="warning"
          title={t('pages.paper.conflict_title')}
          action={
            <div className={styles.conflictActions}>
              <Button
                variant="secondary"
                size="sm"
                loading={conflictBusy === 'reload'}
                disabled={conflictBusy !== null}
                onClick={() => void reloadNote()}
              >
                {t('pages.paper.btn_reload')}
              </Button>
              <Button
                variant="danger"
                size="sm"
                loading={conflictBusy === 'overwrite'}
                disabled={conflictBusy !== null}
                onClick={() => void overwrite()}
              >
                {t('pages.paper.btn_overwrite')}
              </Button>
            </div>
          }
        >
          {t('pages.paper.conflict_message')}
        </Banner>
      )}
      {(saveError !== null || editor.error !== null || structured.error !== null) && (
        <Banner tone="danger" title={t('pages.paper.banner_save_fail')}>
          {saveError ?? structured.error ?? editor.error}
        </Banner>
      )}

      <div className={styles.columns}>
        <div className={styles.stack}>
          {matrix.back && typeof abstract === 'string' && abstract.trim() && (
            <Card title={t('matrix.source.abstract')} collapsible>
              <p>{abstract}</p>
            </Card>
          )}
          <Card
            title={t('pages.paper.card_note')}
            actions={
              note === null ? undefined : (
                <div className={styles.cardActions}>
                  {savingFields && <Badge tone="neutral">{t('pages.paper.state_saving')}</Badge>}
                  {!savingFields && fieldsDirty && (
                    <Badge tone="warning">{t('pages.paper.state_unsaved')}</Badge>
                  )}
                  {!savingFields && !fieldsDirty && structured.savedAt !== null && (
                    <Badge tone="success">{t('pages.paper.state_saved')}</Badge>
                  )}
                  <Button
                    variant="secondary"
                    size="sm"
                    loading={savingFields}
                    disabled={readonly || savingFields || !fieldsDirty || fieldsConflict}
                    onClick={() => void structured.flush()}
                  >
                    {t('pages.paper.btn_save_fields')}
                  </Button>
                </div>
              )
            }
          >
            {noteQuery.isPending ? (
              <Skeleton rows={4} />
            ) : noteQuery.isError ? (
              <ErrorState
                title={t('pages.paper.banner_problem')}
                message={noteQuery.error instanceof Error ? noteQuery.error.message : undefined}
                onRetry={() => void noteQuery.refetch()}
                retryLabel={t('pages.literature.btn_retry')}
              />
            ) : note === null ? (
              <EmptyState
                title={t('pages.paper.note_missing_title')}
                description={t('pages.paper.note_missing_reason')}
                action={
                  <Button
                    variant="primary"
                    loading={creating}
                    disabled={readonly || creating}
                    onClick={() => void createNote()}
                  >
                    {t('pages.paper.note_create')}
                  </Button>
                }
              />
            ) : (
              <div className={styles.formGrid}>
                {FIELD_KEYS.map((field) => (
                  <label key={field} className={styles.field}>
                    <span className={styles.label}>{t(FIELD_LABEL[field])}</span>
                    <textarea
                      className={styles.textarea}
                      aria-label={t(FIELD_LABEL[field])}
                      value={fields[field]}
                      disabled={readonly || !structured.ready}
                      onChange={(event) => {
                        structured.change(JSON.stringify({ ...fields, [field]: event.target.value }))
                        setSaveError(null)
                      }}
                    />
                  </label>
                ))}
              </div>
            )}
          </Card>

          {note !== null && (
            <Card
              title={t('pages.paper.field_body')}
              actions={
                <div className={styles.cardActions}>
                  <NoteHistory editor={editor} readOnly={readonly} />
                  {savingBody && <Badge tone="neutral">{t('pages.paper.state_saving')}</Badge>}
                  {!savingBody && bodyDirty && (
                    <Badge tone="warning">{t('pages.paper.state_unsaved')}</Badge>
                  )}
                  {!savingBody && !bodyDirty && editor.savedAt !== null && (
                    <Badge tone="success">{t('pages.paper.state_saved')}</Badge>
                  )}
                  <Button
                    variant="secondary"
                    size="sm"
                    loading={savingBody}
                    disabled={readonly || savingBody || !bodyDirty || editor.conflict !== null}
                    onClick={() => void editor.flush()}
                  >
                    {t('pages.paper.btn_save_note')}
                  </Button>
                </div>
              }
            >
              <NoteDocument projectId={resolvedProjectId} noteId={note?.note.id} value={editor.text}
                onChange={editor.change} onEditingChange={editor.setEditing} readOnly={readonly || !editor.ready} onSave={editor.flush}>
              <label className={styles.field}>
                <span className="visually-hidden">{t('pages.paper.field_body')}</span>
                <textarea
                  className={`${styles.textarea} ${styles.bodyTextarea}`}
                  aria-label={t('pages.paper.field_body')}
                  value={editor.text}
                  onSelect={(event) => editor.rememberCursor(event.currentTarget.selectionEnd)}
                  disabled={readonly || !editor.ready}
                  onChange={(event) => editor.change(event.target.value)}
                />
              </label>
              </NoteDocument>
            </Card>
          )}
        </div>

        <div className={styles.stack}>
          <Card title={t('pages.paper.attachments')} collapsible>
            <Attachments projectId={resolvedProjectId} paperId={paperId} archived={archived} />
          </Card>
          <Card title={t('pages.paper.card_links')}>
          <RelatedPanel projectId={resolvedProjectId} paperId={paperId} />
          </Card>
        </div>
      </div>
    </Page>
  )
}