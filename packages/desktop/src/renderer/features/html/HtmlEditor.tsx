import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { HTML_PREFIX, embedStyles } from '@researchos/shared'
import { Button, Segmented } from '../../design/components'
import { useT } from '../../i18n'
import { beforeEditorFlush } from '../../lib/query'
import { readFile, withinLimit, type DocumentProps } from './DocumentBody'
import { paintPage, shell } from './render'
import styles from './html.module.css'

type Props = DocumentProps & { source: string; actions: ReactNode }
export default function HtmlEditor(props: Props) {
  const t = useT()
  const { source, readOnly, idea, onChange, actions, query } = props
  const [mode, setMode] = useState('page')
  const [warnings, setWarnings] = useState(0)
  const [error, setError] = useState('')
  const [loaded, setLoaded] = useState(0)
  const frame = useRef<HTMLIFrameElement>(null)
  const input = useRef<HTMLInputElement>(null)
  const painting = useRef<ReturnType<typeof paintPage> | null>(null)
  const latest = useRef(props)
  latest.current = props
  const writable = !!onChange && !readOnly
  const undo = useRef<string[]>([])
  const redo = useRef<string[]>([])
  // Only local changes participate in undo. A disk reload, import, or accepted
  // remote version starts a new history with its own optimistic write token.
  const expected = useRef(props.value)
  const sameHistory = props.value === expected.current
  const mounted = useRef(true)
  useLayoutEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])
  useLayoutEffect(() => {
    if (expected.current === props.value) return
    undo.current = []
    redo.current = []
    expected.current = props.value
  }, [props.value])
  const change = (body: string, remember = true) => {
    const current = latest.current
    if (
      !mounted.current ||
      current.source !== source ||
      current.readOnly ||
      !current.onChange ||
      current.value === body
    )
      return
    if (!withinLimit(body, idea)) {
      setError(t(idea ? 'html.idea_limit' : 'html.note_limit'))
      return
    }
    if (remember) {
      undo.current.push(current.value)
      while (undo.current.length > 40 || undo.current.reduce((n, v) => n + v.length, 0) > 8_000_000)
        undo.current.shift()
      redo.current = []
    }
    setError('')
    expected.current = body
    current.onChange(body)
  }
  const step = (back: boolean) => {
    const item = (back ? undo : redo).current.pop()
    if (item !== undefined) {
      ;(back ? redo : undo).current.push(latest.current.value)
      change(item, false)
    }
  }
  const page = mode !== 'source'
  const sourceOnly = mode === 'source'
  useEffect(() => {
    const host = frame.current
    if (!page || !host || !loaded) return
    const doc = host.contentDocument
    if (!doc || !doc.body) {
      setError(t('html.preview_error'))
      return
    }
    const paint = () => {
      const top = doc.documentElement.scrollTop
      try {
        painting.current = paintPage(doc, source, {
          onEditingChange: (active) => latest.current.onEditingChange?.(active),
          onChange: writable ? (body) => change(body) : undefined,
          onSave: () => {
            if (mounted.current) void latest.current.onSave?.()
          },
          onOpenReference: props.onOpenReference ? (href) => latest.current.onOpenReference?.(href) : undefined,
          image: latest.current.image,
          onWarning: () => setWarnings((n) => n + 1),
          query
        })
        if (!query) doc.documentElement.scrollTop = top
        setWarnings(painting.current.warnings)
        setError('')
      } catch {
        doc.body.replaceChildren()
        setError(t('html.preview_error'))
      }
    }
    const timer = window.setTimeout(paint, mode === 'split' ? 180 : 0)
    return () => {
      window.clearTimeout(timer)
      painting.current?.dispose()
      painting.current = null
    }
  }, [source, mode, loaded, writable, query, page, t])
  useEffect(
    () =>
      beforeEditorFlush(() => {
        painting.current?.commit()
      }),
    [t]
  )
  return (
    <section
      className={styles.editor}
      onKeyDown={(event) => {
        if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 's') {
          event.preventDefault()
          event.stopPropagation()
          void latest.current.onSave?.()
        }
      }}
    >
      <div className={styles.bar}>
        <Segmented
          label={t('pages.notes.mode_label')}
          value={mode}
          onChange={setMode}
          items={['page', 'split', 'source'].map((id) => ({ id, label: t('html.' + id) }))}
        />
        {writable && (
          <div className={styles.actions}>
            {sameHistory && undo.current.length > 0 && (
              <Button variant="ghost" size="sm" onClick={() => step(true)}>
                {t('html.undo')}
              </Button>
            )}
            {sameHistory && redo.current.length > 0 && (
              <Button variant="ghost" size="sm" onClick={() => step(false)}>
                {t('html.redo')}
              </Button>
            )}
            <input
              ref={input}
              type="file"
              accept=".css"
              multiple
              hidden
              onChange={async (event) => {
                const files = Array.from(event.target.files ?? [])
                event.target.value = ''
                if (!files.length) return
                try {
                  if (files.reduce((n, file) => n + file.size, 0) > 5 * 1024 * 1024) throw Error()
                  let result = source
                  for (const file of files) {
                    if (!/\.css$/i.test(file.name)) throw Error()
                    result = embedStyles(result, await readFile(file), file.name)
                  }
                  if (latest.current.source !== source) throw Error()
                  change(HTML_PREFIX + result)
                } catch {
                  setError(t('html.invalid'))
                }
              }}
            />
            <Button size="sm" variant="ghost" onClick={() => input.current?.click()}>
              {t('html.css')}
            </Button>
            {actions}
          </div>
        )}
      </div>
      {error && (
        <p className={styles.warning} role="alert">
          {error}
        </p>
      )}
      {page && warnings > 0 && (
        <div className={styles.warning} role="status">
          {t('html.offline', { count: warnings })}
        </div>
      )}
      <div className={styles.panes} data-split={mode === 'split'}>
        {mode !== 'page' && (
          <textarea
            className={styles.source}
            value={source}
            aria-label={t('html.source')}
            readOnly={!writable}
            spellCheck={false}
            onChange={(event) => change(HTML_PREFIX + event.target.value)}
          />
        )}
        {!sourceOnly && (
          <iframe
            ref={frame}
            className={styles.frame}
            title={t('html.page')}
            sandbox="allow-same-origin"
            referrerPolicy="no-referrer"
            srcDoc={shell}
            onLoad={() => setLoaded((value) => value + 1)}
          />
        )}
      </div>
    </section>
  )
}
