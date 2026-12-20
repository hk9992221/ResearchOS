import { useEffect, useRef, useState, type MutableRefObject } from 'react'
import {
  autocompletion,
  type CompletionContext,
  type CompletionResult
} from '@codemirror/autocomplete'
import { defaultKeymap, history, historyKeymap } from '@codemirror/commands'
import { markdown } from '@codemirror/lang-markdown'
import { defaultHighlightStyle, syntaxHighlighting } from '@codemirror/language'
import { Compartment, EditorState, StateEffect, StateField } from '@codemirror/state'
import {
  Decoration,
  EditorView,
  ViewPlugin,
  drawSelection,
  keymap,
  type DecorationSet,
  type ViewUpdate
} from '@codemirror/view'

import { useT, type Translations } from '../../i18n'
import { Button, IconButton } from '../../design/components'
import { iconFor } from '../../app/icons'
import { noteMatches, type NoteJump, type TextHit } from './note-matches'
import {
  fetchReferenceCandidates,
  parseRosTarget,
  referenceKindLabel,
  referenceTrigger,
  replaceReference,
  rosLinkMatches,
  type ReferenceCandidate
} from './reference'
import { createBlockReference, locateBlockReference } from './block-reference'
import styles from './notes.module.css'

export interface MarkdownEditorControls {
  focus(): void
  insert(text: string): boolean
  selected(): { text: string; offset: number }
  blockLink(noteId: string): string | null
}

export interface MarkdownEditorProps {
  readonly controls?: MutableRefObject<MarkdownEditorControls | null>
  readonly onLocationExpired?: () => void
  readonly jump?: NoteJump
  readonly onDismissJump?: () => void
  readonly onCursor?: (head: number) => void
  readonly value: string
  readonly projectId: string
  readonly readOnly?: boolean
  readonly onChange: (markdown: string) => void
  /** Ctrl/Cmd+S: bypass the debounce and save now. */
  readonly onSave: () => void
  readonly onOpenReference: (href: string) => void
}

const REFERENCE_CLASS = 'cm-ros-link'

const markHit = StateEffect.define<TextHit | null>()
const searchMark = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(marks, transaction) {
    for (const effect of transaction.effects) {
      if (!effect.is(markHit)) continue
      const hit = effect.value
      return hit ? Decoration.set([Decoration.mark({ class: styles.match! }).range(hit.from, hit.to)]) : Decoration.none
    }
    return transaction.docChanged ? Decoration.none : marks
  },
  provide: (field) => EditorView.decorations.from(field)
})

function reveal(view: EditorView, hit: TextHit | undefined, anchor = 0): void {
  const from = hit?.from ?? anchor
  view.dispatch({
    selection: { anchor: from, head: hit?.to ?? from },
    effects: [markHit.of(hit ?? null), EditorView.scrollIntoView(from, { y: 'center' })]
  })
}

/**
 * referenceCompletionSource is the `[[` source, exported so its behaviour is
 * testable without a live editor. It returns null when the trigger is absent.
 */
export function referenceCompletionSource(
  projectId: string,
  t: Translations
): (context: CompletionContext) => Promise<CompletionResult | null> {
  return async (context) => {
    const trigger = referenceTrigger(context.state, context.pos)
    if (trigger === null) return null
    let candidates: ReferenceCandidate[] = []
    try {
      candidates = await fetchReferenceCandidates(projectId, trigger.query)
    } catch {
      return null
    }
    if (candidates.length === 0) return null
    return {
      from: trigger.from,
      options: candidates.map((candidate) => ({
        label: candidate.title === '' ? t('pages.notes.untitled') : candidate.title,
        detail: t(referenceKindLabel(candidate.type)),
        apply: (view, _completion, from, to) => {
          const change = replaceReference(view.state, from, to, candidate)
          view.dispatch({
            changes: change.changes,
            selection: change.selection,
            scrollIntoView: true
          })
        }
      })),
      // Only the query text makes the list stale; a new character re-fetches.
      validFor: /^\[\[[^[\]\n]*$/u
    }
  }
}

function referenceDecorations(view: EditorView): DecorationSet {
  const marks = rosLinkMatches(view.state.doc.toString()).map((match) =>
    Decoration.mark({ class: REFERENCE_CLASS, attributes: { 'data-ros-href': match.href } }).range(
      match.from,
      match.to
    )
  )
  return Decoration.set(marks, true)
}

const referencePlugin = ViewPlugin.fromClass(
  class {
    decorations: DecorationSet

    constructor(view: EditorView) {
      this.decorations = referenceDecorations(view)
    }

    update(update: ViewUpdate): void {
      if (update.docChanged || update.viewportChanged) {
        this.decorations = referenceDecorations(update.view)
      }
    }
  },
  { decorations: (plugin) => plugin.decorations }
)

/**
 * MarkdownEditor is the CodeMirror 6 surface: Markdown highlighting, history,
 * the `[[` picker, clickable `ros://` spans and the immediate-save chord.
 */
export function MarkdownEditor({
  jump,
  controls,
  onLocationExpired,
  onDismissJump,
  onCursor,
  value,
  projectId,
  readOnly = false,
  onChange,
  onSave,
  onOpenReference
}: MarkdownEditorProps): JSX.Element {
  const t = useT()
  const hostRef = useRef<HTMLDivElement>(null)
  const viewRef = useRef<EditorView | null>(null)
  const expiredRef = useRef(onLocationExpired)
  expiredRef.current = onLocationExpired
  const [matches, setMatches] = useState<ReturnType<typeof noteMatches> | null>(null)
  const [linkedHit, setLinkedHit] = useState(false)
  const dismissRef = useRef(onDismissJump)
  dismissRef.current = linkedHit || (jump?.query && matches) ? onDismissJump : undefined
  const cursorRef = useRef(onCursor)
  cursorRef.current = onCursor
  const onChangeRef = useRef(onChange)
  const onSaveRef = useRef(onSave)
  const onOpenReferenceRef = useRef(onOpenReference)
  const suppressRef = useRef(false)
  onChangeRef.current = onChange
  onSaveRef.current = onSave
  onOpenReferenceRef.current = onOpenReference

  const readOnlyRef = useRef(readOnly)
  readOnlyRef.current = readOnly
  const readonlyCompartment = useRef(new Compartment())
  const editableCompartment = useRef(new Compartment())

  useEffect(() => {
    const host = hostRef.current
    if (host === null) return

    const source = referenceCompletionSource(projectId, t)
    const view = new EditorView({
      parent: host,
      state: EditorState.create({
        doc: value,
        extensions: [
          markdown(),
          history(),
          drawSelection(),
          EditorView.lineWrapping,
          syntaxHighlighting(defaultHighlightStyle, { fallback: true }),
          autocompletion({ override: [source], activateOnTyping: true }),
          keymap.of([
            {
              key: 'Mod-s',
              preventDefault: true,
              run: () => {
                onSaveRef.current()
                return true
              }
            },
            {
              key: 'Escape',
              run: () => {
                if (!dismissRef.current) return false
                dismissRef.current()
                return true
              }
            },
            ...defaultKeymap,
            ...historyKeymap
          ]),
          readonlyCompartment.current.of(EditorState.readOnly.of(readOnlyRef.current)),
          editableCompartment.current.of(EditorView.editable.of(!readOnlyRef.current)),
          referencePlugin,
          searchMark,
          EditorView.domEventHandlers({
            mousedown: (event) => {
              const target = event.target
              if (!(target instanceof HTMLElement)) return false
              const element = target.closest<HTMLElement>('[data-ros-href]')
              if (element === null) return false
              const href = element.dataset.rosHref
              if (href === undefined) return false
              event.preventDefault()
              onOpenReferenceRef.current(href)
              return true
            }
          }),
          EditorView.updateListener.of((update) => {
            if ((update.selectionSet || update.docChanged) && !suppressRef.current) {
              cursorRef.current?.(update.state.selection.main.head)
            }
            if (!update.docChanged) return
            setMatches(null)
            setLinkedHit(false)
            if (!suppressRef.current) onChangeRef.current(update.state.doc.toString())
          }),
          EditorView.theme({
            '&': { height: '100%', fontSize: 'var(--text-body-size)' },
            '.cm-scroller': {
              fontFamily: 'var(--font-mono)',
              lineHeight: 'var(--line-height-body)',
              overflow: 'auto'
            },
            '.cm-content': { padding: 'var(--space-3)', caretColor: 'var(--text-primary)' },
            '.cm-ros-link': { color: 'var(--accent-default)', textDecoration: 'underline' },
            '&.cm-focused': { outline: 'none' },
            '.cm-gutters': { backgroundColor: 'transparent', border: 'none' }
          })
        ]
      })
    })
    viewRef.current = view
    if (controls) controls.current = {
      focus() { view.focus() },
      insert(text) {
        if (readOnlyRef.current) return false
        view.dispatch(view.state.replaceSelection(text))
        view.focus()
        return true
      },
      selected() {
        const selection = view.state.selection.main
        return { text: view.state.sliceDoc(selection.from, selection.to), offset: Array.from(view.state.sliceDoc(0, selection.from)).length }
      },
      blockLink(noteId) {
        if (readOnlyRef.current) return null
        const result = createBlockReference(view.state.doc.toString(), view.state.selection.main.head, noteId)
        if (result.location.from === result.location.to) return null
        if (result.insertion) view.dispatch({ changes: { from: result.insertion.from, insert: result.insertion.text } })
        return result.href
      }
    }
    return () => {
      if (controls) controls.current = null
      view.destroy()
      viewRef.current = null
    }
    // The editor is created once per note route; `value` changes are applied
    // below instead of rebuilding the view and losing history/selection.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [projectId])

  useEffect(() => {
    const view = viewRef.current
    if (view === null) return
    const current = view.state.doc.toString()
    if (current === value) return
    suppressRef.current = true
    view.dispatch({
      changes: { from: 0, to: current.length, insert: value },
      selection: { anchor: Math.min(view.state.selection.main.anchor, value.length) }
    })
    suppressRef.current = false
  }, [value])

  useEffect(() => {
    const view = viewRef.current
    if (view === null) return
    view.dispatch({
      effects: [
        editableCompartment.current.reconfigure(EditorView.editable.of(!readOnly)),
        readonlyCompartment.current.reconfigure(EditorState.readOnly.of(readOnly))
      ]
    })
  }, [readOnly])

  useEffect(() => {
    const view = viewRef.current
    if (!view) return
    setLinkedHit(false)
    if (!jump) {
      setMatches(null)
      if (view.state.field(searchMark).size) {
        view.dispatch({ selection: { anchor: view.state.selection.main.head }, effects: markHit.of(null) })
      }
      return
    }
    const text = view.state.doc.toString()
    if (jump.block) {
      const location = locateBlockReference(text, jump.block)
      if (location) {
        setMatches(null)
        setLinkedHit(true)
        reveal(view, location)
        view.focus()
        return
      }
      expiredRef.current?.()
      setLinkedHit(true)
    }
    if (jump.annotation) {
      const link = rosLinkMatches(text).find(({ href }) => parseRosTarget(href)?.annotation === jump.annotation)
      if (link) {
        setMatches(null)
        setLinkedHit(true)
        reveal(view, link)
        view.focus()
        return
      }
    }
    if (!jump.query && !jump.heading && jump.cursor !== undefined && Number.isSafeInteger(jump.cursor)) {
      setMatches(null)
      reveal(view, undefined, Math.min(text.length, Math.max(0, jump.cursor)))
      view.focus()
      return
    }
    const result = noteMatches(text, jump.query, jump.offset, jump.heading)
    setMatches(result)
    reveal(view, result.at(result.index), result.anchor)
    if (jump.query) view.focus()
  }, [jump, projectId])

  const step = (delta: number) => {
    const view = viewRef.current
    if (!view || !matches?.hits.length) return
    const index = (matches.index + delta + matches.hits.length) % matches.hits.length
    setMatches({ ...matches, index })
    reveal(view, matches.at(index))
  }
  return (
    <>
      {jump?.query && matches && (
        <div className={styles.matchBar}>
          <span title={jump.query}>{jump.query}</span>
          <output>{matches.hits.length ? matches.index + 1 : 0} / {matches.hits.length}</output>
          <IconButton
            icon={iconFor('chevronUp')}
            label={t('pages.notes.match_prev')}
            size="sm"
            disabled={matches.hits.length < 2}
            onClick={() => step(-1)}
          />
          <IconButton
            icon={iconFor('chevronDown')}
            label={t('pages.notes.match_next')}
            size="sm"
            disabled={matches.hits.length < 2}
            onClick={() => step(1)}
          />
          <IconButton
            icon={iconFor('close')}
            label={t('pages.notes.match_close')}
            size="sm"
            onClick={onDismissJump}
          />
        </div>
      )}
      {linkedHit && (
        <div className={styles.matchBar}>
          <Button size="sm" variant="ghost" onClick={onDismissJump}>{t('pages.notes.clear_highlight')}</Button>
        </div>
      )}
      <div ref={hostRef} className={styles.editor} data-testid="markdown-editor" />
    </>
  )
}