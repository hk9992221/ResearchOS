import { useCallback, useEffect, useRef, useState } from 'react'
import { useQueryClient, type QueryClient } from '@tanstack/react-query'

import { htmlSource } from '@researchos/shared'
import type { NoteBodyView, PaperNoteView } from '@researchos/shared'
import { translate } from '../../i18n'
import { queryKeys, registerFlushHandler } from '../../lib/query'
import { rememberPosition, rememberWork, useWorkspaceStatus } from '../../lib/work-resume'
import { pushToast } from '../../state/toasts'
import { createBodySaver, type BodySaverOptions, type SaveConflict, type SaveState } from './body-saver'

interface BodyEditorOptions {
  projectId: string | null
  noteId?: string
  paperId?: string | null
  markdown?: string
  hash?: string | null
  save?: (value: string, token: string, original?: string) => ReturnType<NonNullable<BodySaverOptions['save']>>
  kind?: 'body' | 'fields'
  title?: string
  readOnly?: boolean
}

interface EditorState {
  text: string
  state: SaveState
  savedAt: string | null
  conflict: SaveConflict | null
  error: string | null
}

const initial: EditorState = { text: '', state: 'saved', savedAt: null, conflict: null, error: null }

interface Draft {
  markdown: string
  hash: string
}

function validDraft(value: unknown, fields: boolean): value is Draft {
  if (!value || typeof value !== 'object' || !('hash' in value) || !('markdown' in value) ||
    typeof value.hash !== 'string' || typeof value.markdown !== 'string') return false
  if (!fields) return true
  const parsed = JSON.parse(value.markdown)
  return ['summary', 'problem', 'method', 'contribution', 'limitations', 'understanding']
    .every((key) => typeof parsed?.[key] === 'string')
}

function readDraft(key: string, fields: boolean): Draft | undefined {
  try {
    const stored: unknown = JSON.parse(window.localStorage.getItem(key) ?? 'null')
    return validDraft(stored, fields) ? stored : undefined
  } catch {
    return undefined
  }
}

type Session = ReturnType<typeof startSession>
const sessions = new WeakMap<QueryClient, Map<string, Session>>()

function startSession(
  client: QueryClient,
  root: string,
  { projectId, noteId, paperId, markdown, hash, save, title, readOnly, kind = 'body' }: BodyEditorOptions & {
    projectId: string
    noteId: string
    markdown: string
  }
) {
  const draftKey = ['noteDraft', root, projectId, noteId, kind] as const
  const storageKey = 'researchos.draft.v1:' + JSON.stringify(draftKey)
  const cached = readOnly ? undefined : client.getQueryData<Draft>(draftKey) ?? readDraft(storageKey, kind === 'fields')
  const draft = cached?.markdown === markdown ? undefined : cached
  let warned = false
  function persist(value: Draft | null): void {
    try {
      if (value) window.localStorage.setItem(storageKey, JSON.stringify(value))
      else window.localStorage.removeItem(storageKey)
    } catch {
      if (!warned) pushToast({ tone: 'error', title: translate('pages.notes.draft_unavailable') })
      warned = true
    }
  }
  if (cached) {
    client.removeQueries({ queryKey: draftKey, exact: true })
    if (!draft) persist(null)
  }
  const listeners = new Set<(value: EditorState) => void>()
  let subscribed = 0
  let current = { ...initial, text: draft?.markdown ?? markdown }
  const update = (patch: Partial<EditorState>): void => {
    current = { ...current, ...patch }
    for (const listener of listeners) listener(current)
  }

  let original = draft && draft.hash !== hash ? undefined : markdown
  const writer = createBodySaver({
    projectId,
    noteId,
    initialHash: draft?.hash ?? hash ?? '',
    initialMarkdown: draft ? undefined : markdown,
    save: save ? (value, token) => save(value, token, original) : undefined,
    onState: (state) => {
      if (state === 'saved') persist(null)
      update({ state })
    },
    onConflict: (conflict) => update({ conflict }),
    onError: (cause) => update({ error: cause instanceof Error ? cause.message : String(cause) }),
    onSaved: (result, written) => {
      original = written
      const next = writer.draft()
      if (next !== null) persist(next)
      if (title) rememberWork(root, { kind: 'note', projectId, entityId: noteId, title })
      if (kind === 'body') {
        client.setQueryData<NoteBodyView>(['notes', projectId, 'body', noteId], {
          noteId, markdown: written, hash: result.fileHash, state: 'ok'
        })
        if (paperId) {
          client.setQueryData<PaperNoteView | null>(
            ['literature', projectId, 'paperNote', paperId],
            (prev) => prev?.note.id === noteId ? {
              ...prev,
              note: { ...prev.note, updatedAt: result.savedAt, fileHash: result.fileHash },
              bodyMd: written,
              bodyHash: result.fileHash
            } : prev
          )
        }
        void client.invalidateQueries({ queryKey: ['notes', projectId, 'history', noteId] })
      }
      void client.invalidateQueries({ queryKey: queryKeys.notes.detail(projectId, noteId) })
      void client.invalidateQueries({ queryKey: ['notes', projectId, 'list'] })
      void client.invalidateQueries({ queryKey: ['notes', projectId, 'links', noteId] })
      update({ savedAt: result.savedAt, conflict: null, error: null })
    }
  })
  if (draft) {
    writer.schedule(draft.markdown)
    pushToast({ tone: 'info', title: translate('pages.notes.draft_recovered') })
  }
  let cursor: number | undefined
  let cursorTimer: number | undefined
  const persistCursor = () => {
    window.clearTimeout(cursorTimer)
    if (cursor !== undefined) rememberPosition(root, projectId, { kind: 'note', entityId: noteId, cursor })
    if (cursor !== undefined && title) rememberWork(root, {kind:'note', projectId, entityId:noteId, title, cursor})
    cursor = undefined
  }
  const detach = registerFlushHandler(async (_reason, requireSaved) => {
    persistCursor()
    await writer.flush()
    if (requireSaved && writer.pending() !== null) {
      throw new Error(translate('pages.notes.toast_save_fail'))
    }
  })

  return {
    rememberCursor(head: number): void {
      cursor = head
      window.clearTimeout(cursorTimer)
      cursorTimer = window.setTimeout(persistCursor, 200)
    },
    subscribe(listener: (value: EditorState) => void, release: () => void): () => void {
      subscribed++
      listeners.add(listener)
      listener(current)
      return () => {
        listeners.delete(listener)
        if (listeners.size !== 0) return
        persistCursor()
        const generation = subscribed
        // A quick return to this note can rejoin the writer until the last write settles.
        void writer.flush().then(() => {
          if (generation !== subscribed) return
          release()
          detach()
          const unsaved = writer.draft()
          if (unsaved !== null) {
            client.setQueryData(draftKey, unsaved)
            pushToast({ tone: 'error', title: translate('pages.notes.toast_save_fail') })
          }
        })
      }
    },
    change(next: string): void {
      update({ text: next, error: null })
      writer.schedule(next)
      persist(writer.draft())
    },
    async flush(): Promise<boolean> {
      await writer.flush()
      return writer.pending() === null
    },
    refreshHash(next:string, token:string) {
      if (kind==='body' && current.state==='saved' && writer.pending()===null && next!==current.text &&
          (htmlSource(next)!==null || htmlSource(current.text)!==null)) {
        original=next
        writer.acceptDisk(next,token)
        update({text:next,conflict:null,error:null})
      } else writer.refreshHash(next,token)
    },
    acceptDisk(text: string, token: string): void {
      original = text
      writer.acceptDisk(text, token)
      update({ text, conflict: null, error: null })
    },
    async overwrite(diskHash?: string): Promise<void> {
      const conflict = current.conflict
      if (conflict === null) return
      await writer.overwrite({ ...conflict, diskHash: diskHash ?? conflict.diskHash })
    }
  }
}

/** A single writer owns the optimistic hash for each open note, including during navigation. */
export function useBodyEditor(options: BodyEditorOptions) {
  const { projectId, noteId, markdown, kind = 'body', readOnly } = options
  const workspace = useWorkspaceStatus()
  const root = workspace.data?.root ?? null
  const client = useQueryClient()
  const session = useRef<Session | null>(null)
  const [state, setState] = useState(initial)
  const loaded = markdown !== undefined
  const identity = root && projectId && noteId && loaded ? JSON.stringify([root, projectId, noteId, kind, !!readOnly]) : null
  const [editing,setEditing] = useState(false)
  const [connected, setConnected] = useState<string | null>(null)

  useEffect(() => {
    if (!root || !identity || projectId === null || !noteId || markdown === undefined) {
      setConnected(null)
      return
    }
    let open = sessions.get(client)
    if (!open) {
      open = new Map()
      sessions.set(client, open)
    }
    const key = identity
    const active = open.get(key) ?? startSession(client, root, { ...options, projectId, noteId, markdown })
    open.set(key, active)
    session.current = active
    setConnected(key)
    const unsubscribe = active.subscribe(setState, () => open.delete(key))
    return () => {
      session.current = null
      unsubscribe()
    }
    // Token and text are initial values. A background refetch must not overwrite pending edits.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client, identity])

  useEffect(() => {
    if (!editing && markdown !== undefined && options.hash) session.current?.refreshHash(markdown, options.hash)
  }, [markdown, options.hash, editing])

  const rememberCursor = useCallback((head: number) => {
    if (!readOnly) session.current?.rememberCursor(head)
  }, [readOnly])
  const change = useCallback((next: string) => {
    if (!readOnly) session.current?.change(next)
  }, [readOnly])
  const flush = useCallback(() => session.current?.flush() ?? Promise.resolve(false), [])
  const acceptDisk = (value: string, token: string) => session.current?.acceptDisk(value, token)
  const overwrite = (diskHash?: string) => session.current?.overwrite(diskHash)
  const ready = identity !== null && identity === connected
  return { ...state, projectId, noteId, ready, setEditing, rememberCursor, text: ready ? state.text : markdown ?? '',
    error: workspace.error?.message ?? state.error, change, flush, acceptDisk, overwrite }
}
