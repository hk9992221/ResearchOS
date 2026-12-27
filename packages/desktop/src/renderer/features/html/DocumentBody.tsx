import { lazy, Suspense, useLayoutEffect, useRef, useState, useSyncExternalStore, type ReactNode } from 'react'
import { HTML_PREFIX, embedStyles, htmlSource, importPage, isUnknownPage, decodeText } from '@researchos/shared'
import { Button, Modal } from '../../design/components'
import { readStorage, writeStorage } from '../../lib/storage'
import { useT } from '../../i18n'
import styles from './html.module.css'

const storageKey = 'researchos.html.enabled'
const HtmlEditor = lazy(() => import('./HtmlEditor'))
const notify = 'researchos-html-changed'
function subscribe(listener: () => void) {
  window.addEventListener(notify, listener)
  window.addEventListener('storage', listener)
  return () => {
    window.removeEventListener(notify, listener)
    window.removeEventListener('storage', listener)
  }
}
export function useHtmlEnabled() {
  return useSyncExternalStore(
    subscribe,
    () => readStorage(storageKey) === '1',
    () => false
  )
}
export function setHtmlEnabled(value: boolean) {
  writeStorage(storageKey, value ? '1' : '0')
  window.dispatchEvent(new Event(notify))
}

export interface DocumentProps {
  value: string
  readOnly?: boolean
  idea?: boolean
  onChange?: (value: string) => void
  onSave?: () => void | Promise<unknown>
  onEditingChange?: (active: boolean) => void
  onTitle?: (value: string) => void
  onCreate?: (value: string, title: string) => Promise<void>
  onOpenReference?: (href: string) => void
  query?: string
  children?: ReactNode
  image?: (path: string, signal: AbortSignal) => Promise<string | null>
}

export function withinLimit(body: string, idea?: boolean) {
  return idea
    ? body.length <= 200000 && Array.from(body).length <= 100000
    : body.length <= 5 * 1024 * 1024 && new TextEncoder().encode(body).length <= 5 * 1024 * 1024
}
export async function readFile(file: File) {
  if (file.size > 5 * 1024 * 1024) throw new Error('File too large')
  return new TextDecoder('utf-8', { fatal: true }).decode(await file.arrayBuffer())
}
function pageTitle(html: string, fallback: string) {
  const text =
    /<title\b[^>]*>([^<]+)<\/title>/i.exec(html)?.[1] ?? /<h1\b[^>]*>([^<]+)<\/h1>/i.exec(html)?.[1] ?? fallback
  return Array.from(decodeText(text.trim())).slice(0, 200).join('')
}

export function DocumentBody(props: DocumentProps) {
  const enabled = useHtmlEnabled()
  const source = htmlSource(props.value)
  if (isUnknownPage(props.value)) return <pre className={styles.disabled}>{props.value}</pre>
  if (!enabled) {
    return source === null ? <>{props.children}</> : <pre className={styles.disabled}>{source}</pre>
  }
  return <ActiveBody {...props} source={source} />
}

function ActiveBody(props: DocumentProps & { source: string | null }) {
  const { source, children, onChange, value, readOnly, idea } = props
  const t = useT()
  const input = useRef<HTMLInputElement>(null)
  const [pending, setPending] = useState<{ body: string; title: string; original: string } | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const [prior, setPrior] = useState<{ value: string; imported: string } | null>(null)
  const latest = useRef(props)
  latest.current = props
  const mounted = useRef(true)
  useLayoutEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])
  useLayoutEffect(() => {
    if (prior && prior.imported !== value) setPrior(null)
  }, [value, prior])
  const apply = (body: string, title: string) => {
    if (!mounted.current || !onChange || readOnly) return
    setPrior({ value, imported: body })
    onChange(body)
    props.onTitle?.(title)
    setPending(null)
    setError('')
  }
  const accept = (html: string, fallback = '') => {
    const body = HTML_PREFIX + html
    if (!html.trim() || !withinLimit(body, idea)) {
      setError(t(idea ? 'html.idea_limit' : 'html.note_limit'))
      return
    }
    const title = pageTitle(html, fallback)
    if (value.trim()) setPending({ body, title, original: value })
    else apply(body, title)
  }
  const openFile = async (files: File[]) => {
    const pages = files.filter((file) => /\.html?$/i.test(file.name))
    const file = pages[0]
    if (pages.length !== 1 || !file || files.some((f) => !/\.(?:html?|css)$/i.test(f.name))) {
      setError(t('html.invalid'))
      return
    }
    setBusy(true)
    try {
      if (files.reduce((size, f) => size + f.size, 0) > 5 * 1024 * 1024) throw new Error()
      let html = await readFile(file)
      for (const css of files.filter((f) => f !== file)) html = embedStyles(html, await readFile(css), css.name)
      if (!mounted.current || latest.current.value !== value || latest.current.readOnly) throw new Error()
      accept(html, file.name.replace(/\.html?$/i, ''))
    } catch {
      setError(t('html.invalid'))
    } finally {
      setBusy(false)
    }
  }
  if (source === null && (!onChange || readOnly)) return <>{children}</>
  const browse = onChange && !readOnly && (
    <>
      <input
        hidden
        type="file"
        accept=".html,.htm,.css"
        multiple
        ref={input}
        onChange={(event) => {
          const files = Array.from(event.target.files ?? [])
          event.target.value = ''
          if (files.length) void openFile(files)
        }}
      />
      <Button size="sm" variant="ghost" disabled={busy} onClick={() => input.current?.click()}>
        {t('html.import')}
      </Button>
    </>
  )
  return (
    <>
      {source === null ? (
        <div
          className={styles.importHost}
          onPasteCapture={(event) => {
            const html = importPage(event.clipboardData.getData('text/plain'))
            if (html === null || readOnly || !onChange) return
            event.preventDefault()
            event.stopPropagation()
            accept(html)
          }}
        >
          {children}
          <div className={styles.actions}>
            {browse}
            {value.trimStart().startsWith('<') && (
              <Button variant="ghost" size="sm" onClick={() => accept(value)}>
                {t('html.open')}
              </Button>
            )}
          </div>
        </div>
      ) : (
        <Suspense fallback={<pre className={styles.disabled}>{source.slice(0, 1000)}</pre>}>
          <HtmlEditor
            {...props}
            source={source}
            actions={
              <>
                {browse}
                {prior?.imported === value && !readOnly && (
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => {
                      onChange?.(prior.value)
                      setPrior(null)
                    }}
                  >
                    {t('html.undo_import')}
                  </Button>
                )}
              </>
            }
          />
        </Suspense>
      )}
      {error && (
        <p className={styles.warning} role="alert">
          {error}
        </p>
      )}
      {pending && (
        <Modal
          open
          title={t('html.replace_title')}
          onClose={() => {
            if (!busy) setPending(null)
          }}
          footer={
            <>
              <Button variant="secondary" disabled={busy} onClick={() => setPending(null)}>
                {t('pages.notes.btn_cancel')}
              </Button>
              <Button
                variant="danger"
                disabled={busy || readOnly}
                onClick={async () => {
                  setBusy(true)
                  try {
                    if (pending.original !== value) throw Error(t('html.conflict'))
                    if (props.onSave && (await props.onSave()) === false) throw Error(t('html.save_error'))
                    if (latest.current.value !== value || latest.current.readOnly)
                      throw Error(t('html.conflict'))
                    apply(pending.body, pending.title)
                  } catch (cause) {
                    setError(String(cause))
                    setPending(null)
                  } finally {
                    setBusy(false)
                  }
                }}
              >
                {t('html.replace')}
              </Button>
              {props.onCreate && (
                <Button
                  variant="primary"
                  disabled={busy || readOnly}
                  onClick={async () => {
                    setBusy(true)
                    try {
                      await props.onCreate?.(pending.body, pending.title || t('html.page'))
                      setPending(null)
                    } catch (e) {
                      setError(String(e))
                      setPending(null)
                    } finally {
                      setBusy(false)
                    }
                  }}
                >
                  {t('html.new')}
                </Button>
              )}
            </>
          }
        >
          <strong>{pending.title}</strong>
          <DocumentBody value={pending.body} readOnly />
        </Modal>
      )}
    </>
  )
}
