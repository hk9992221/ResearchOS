/**
 * The body-save state machine behind the editor.
 *
 * a save runs 600 ms after the last edit, the close flush saves
 * whatever is pending, and a stale hash is never overwritten implicitly. The
 * controller owns the timer and the token, so the React component only routes
 * text and renders the state it reports.
 */

import type { SaveResult } from '@researchos/shared'

import { conflictHashes, isConflict, notesApi } from './notes-api'

export type SaveState = 'saved' | 'unsaved' | 'saving' | 'conflict' | 'error'

export const SAVE_DEBOUNCE_MS = 600
type BodySaveResult = Pick<SaveResult, 'fileHash' | 'savedAt'>

export interface SaveConflict {
  readonly diskHash: string
  readonly expectedHash: string
}

export interface BodySaverOptions {
  readonly projectId: string
  readonly noteId: string
  readonly initialHash: string
  readonly initialMarkdown?: string
  readonly debounceMs?: number
  readonly save?: (markdown: string, baseHash: string) => Promise<BodySaveResult>
  readonly onState: (state: SaveState) => void
  readonly onConflict: (conflict: SaveConflict, markdown: string) => void
  readonly onSaved?: (result: BodySaveResult, markdown: string) => void
  readonly onError?: (error: unknown) => void
}

export interface BodySaver {
  schedule(markdown: string): void
  /** Save now (Ctrl/Cmd+S, mode switch, flush); resolves when the write ends. */
  flush(): Promise<void>
  /** Accept the disk: new token, and the buffer is no longer dirty. */
  acceptDisk(markdown: string, hash: string): void
  refreshHash(markdown: string, hash: string): void
  /** Overwrite the disk after a conflict: the new token is the disk hash. */
  overwrite(conflict: SaveConflict): Promise<void>
  pending(): string | null
  draft(): { markdown: string; hash: string } | null
  dispose(): Promise<void>
}

export function createBodySaver(options: BodySaverOptions): BodySaver {
  const debounceMs = options.debounceMs ?? SAVE_DEBOUNCE_MS
  const save =
    options.save ??
    ((markdown: string, baseHash: string) => notesApi.saveBody(options.projectId, options.noteId, markdown, baseHash))
  let baseHash = options.initialHash
  let pending: string | null = null
  let lastSaved: string | null = options.initialMarkdown ?? null
  let timer: number | null = null
  let inFlight: Promise<void> | null = null
  let disposed = false
  let conflicted = false

  const setState = (state: SaveState): void => {
    if (!disposed) options.onState(state)
  }

  const clearTimer = (): void => {
    if (timer !== null) {
      window.clearTimeout(timer)
      timer = null
    }
  }

  // Only this loop owns the write token. All concurrent flushes join it.
  const drain = async (): Promise<void> => {
    while (pending !== null && !conflicted) {
      const markdown = pending
      if (markdown === lastSaved) {
        pending = null
        setState('saved')
        return
      }
      setState('saving')
      let result: BodySaveResult
      try {
        result = await save(markdown, baseHash)
      } catch (error) {
        if (isConflict(error)) {
          conflicted = true
          setState('conflict')
          if (!disposed) {
            options.onConflict({ diskHash: conflictHashes(error).diskHash, expectedHash: baseHash }, pending ?? markdown)
          }
        } else {
          setState('error')
          if (!disposed) options.onError?.(error)
        }
        return
      }
      baseHash = result.fileHash
      lastSaved = markdown
      if (pending === markdown) pending = null
      options.onSaved?.(result, markdown)
      setState(pending === null ? 'saved' : 'unsaved')
    }
  }

  const flush = (): Promise<void> => {
    clearTimer()
    if (inFlight !== null) return inFlight
    if (pending === null || conflicted) return Promise.resolve()
    inFlight = drain().finally(() => {
      inFlight = null
    })
    return inFlight
  }

  return {
    schedule(markdown: string): void {
      if (disposed) return
      pending = markdown
      if (conflicted || inFlight !== null) return
      setState('unsaved')
      clearTimer()
      timer = window.setTimeout(() => void flush(), debounceMs)
    },
    flush,
    refreshHash(markdown: string, hash: string): void {
      // The token covers frontmatter too. Adopt metadata-only changes, never a different body.
      if (!conflicted && inFlight === null && lastSaved === markdown) baseHash = hash
    },
    acceptDisk(markdown: string, hash: string): void {
      clearTimer()
      conflicted = false
      baseHash = hash
      pending = null
      lastSaved = markdown
      setState('saved')
    },
    async overwrite(conflict: SaveConflict): Promise<void> {
      baseHash = conflict.diskHash
      conflicted = false
      setState('unsaved')
      await flush()
    },
    pending(): string | null {
      return pending
    },
    draft() {
      return pending === null ? null : { markdown: pending, hash: baseHash }
    },
    async dispose(): Promise<void> {
      if (disposed) return
      disposed = true
      await flush()
    }
  }
}