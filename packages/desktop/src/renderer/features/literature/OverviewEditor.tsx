/**
 * Literature overview: the project's papers as a comparison table over the
 * Paper Note fields, plus the free Markdown synthesis. The synthesis is one
 * `kind=overview` note; saving carries `baseHash` so a file edited outside the
 * app asks before it is overwritten, and `ros://` links in the body navigate
 * to the referenced entity (a `paper` link with `#page=N` opens the reader on
 * that page).
 */

import { registerFlushHandler } from '../../lib/query'
import { useEffect, useMemo, useRef, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import ReactMarkdown, { defaultUrlTransform } from 'react-markdown'
import rehypeKatex from 'rehype-katex'
import remarkGfm from 'remark-gfm'
import remarkMath from 'remark-math'
import 'katex/dist/katex.min.css'

import type { PaperFilters } from '@researchos/shared'
import { AppError, AppErrorCode } from '@researchos/shared'

import {
  Badge,
  Banner,
  Button,
  Card,
  EmptyState,
  ErrorState,
  Skeleton
} from '../../design/components'
import { useT } from '../../i18n'
import { useNavigate } from 'react-router-dom'
import { literatureApi } from './api'
import { rosDestination, rosHrefs } from './model'
import { ReviewComparison } from './ReviewComparison'
import styles from './literature.module.css'

type Mode = 'source' | 'split' | 'preview'

export interface OverviewEditorProps {
  readonly projectId: string
  readonly archived: boolean
  readonly selected?: readonly string[]
  readonly filters?: PaperFilters
  readonly current?: readonly string[] | null
}

export function OverviewEditor({ projectId, archived, selected = [], filters = {}, current = null }: OverviewEditorProps): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const queryClient = useQueryClient()
  const [mode, setMode] = useState<Mode>('split')
  const [markdown, setMarkdown] = useState('')
  const [baseHash, setBaseHash] = useState<string | null>(null)
  const [dirty, setDirty] = useState(false)
  const [saving, setSaving] = useState(false)
  const [savedAt, setSavedAt] = useState<string | null>(null)
  const [saveError, setSaveError] = useState<string | null>(null)
  const [conflict, setConflict] = useState(false)
  const lastLoaded = useRef<string | null>(null)

  const overviewQuery = useQuery({
    queryKey: ['literature', projectId, 'overview'],
    queryFn: () => literatureApi.overview(projectId)
  })

  useEffect(() => {
    if (overviewQuery.data === undefined || saving) return
    const marker = overviewQuery.data?.bodyHash ?? ''
    if (dirty && lastLoaded.current !== null) {
      if (lastLoaded.current !== marker) setConflict(true)
      return
    }
    lastLoaded.current = marker
    setMarkdown(overviewQuery.data?.markdown ?? '')
    setBaseHash(overviewQuery.data?.bodyHash ?? null)
    setDirty(false)
  }, [overviewQuery.data, dirty, saving])

  const save = async (force?: string): Promise<boolean> => {
    setSaving(true)
    setSaveError(null)
    setConflict(false)
    try {
      const saved = await literatureApi.saveOverview(
        projectId,
        markdown,
        force ?? baseHash ?? undefined
      )
      lastLoaded.current = saved.fileHash
      setBaseHash(saved.fileHash)
      setSavedAt(saved.savedAt)
      setDirty(false)
      await queryClient.invalidateQueries({ queryKey: ['literature', projectId, 'overview'] })
      return true
    } catch (cause) {
      if (cause instanceof AppError && cause.code === AppErrorCode.Conflict) {
        setConflict(true)
      }
      setSaveError(cause instanceof Error ? cause.message : String(cause))
      return false
    } finally {
      setSaving(false)
    }
  }

  useEffect(() => registerFlushHandler(async (reason, requireSaved) => {
    if (!requireSaved || reason === 'end-session' || (!dirty && !saving)) return
    if (saving || archived || conflict || !await save()) throw Error('Unsaved overview')
  }))

  const reload = async (): Promise<void> => {
    const fresh = await overviewQuery.refetch()
    lastLoaded.current = fresh.data?.bodyHash ?? ''
    setMarkdown(fresh.data?.markdown ?? '')
    setBaseHash(fresh.data?.bodyHash ?? null)
    setDirty(false)
    setConflict(false)
    setSaveError(null)
  }

  const overwrite = async (): Promise<void> => {
    const fresh = await literatureApi.overview(projectId)
    await save(fresh?.bodyHash ?? undefined)
  }

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent): void => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
        event.preventDefault()
        if (!dirty || saving || archived) return
        void save()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  })

  const refs = useMemo(() => rosHrefs(markdown), [markdown])

  const openRef = (href: string): void => {
    const destination = rosDestination(href, projectId)
    if (destination !== undefined) navigate(destination)
  }

  const previewComponents = useMemo(
    () => ({
      a: ({
        href,
        children,
        node: _node,
        ...rest
      }: React.ComponentPropsWithoutRef<'a'> & { node?: unknown }) => {
        if (href === undefined || !href.startsWith('ros://')) {
          return (
            <a {...rest} href={href} target="_blank" rel="noreferrer">
              {children}
            </a>
          )
        }
        const destination = rosDestination(href, projectId)
        if (destination === undefined) {
          return <span className={styles.rosMissing}>{children}</span>
        }
        return (
          <button type="button" className={styles.rosLink} onClick={() => navigate(destination)}>
            {children}
          </button>
        )
      }
    }),
    [projectId, navigate]
  )

  if (overviewQuery.isPending && !dirty) return <Skeleton rows={10} />
  if (overviewQuery.isError && !dirty) {
    return (
      <ErrorState
        title={t('pages.literature.overview_banner')}
        message={overviewQuery.error instanceof Error ? overviewQuery.error.message : undefined}
        onRetry={() => void overviewQuery.refetch()}
        retryLabel={t('pages.literature.btn_retry')}
      />
    )
  }

  const editorColumn = (
    <textarea
      className={styles.editor}
      aria-label={t('pages.literature.overview_editor')}
      value={markdown}
      placeholder={t('pages.literature.overview_placeholder')}
      disabled={archived || saving}
      onChange={(event) => {
        setMarkdown(event.target.value)
        setDirty(true)
        setSaveError(null)
      }}
    />
  )
  const previewColumn = (
    <div className={styles.preview}>
      <ReactMarkdown
        remarkPlugins={[remarkGfm, remarkMath]}
        rehypePlugins={[rehypeKatex]}
        components={previewComponents}
        urlTransform={(url) => (url.startsWith('ros://') ? url : defaultUrlTransform(url))}
      >
        {markdown}
      </ReactMarkdown>
    </div>
  )

  return (
    <div className={styles.stack}>
      {archived && <Banner tone="warning">{t('pages.literature.archived_banner')}</Banner>}
      {conflict && (
        <Banner
          tone="warning"
          title={t('pages.literature.conflict_title')}
          action={
            <div className={styles.footerRow}>
              <Button variant="secondary" size="sm" onClick={() => void reload()}>
                {t('pages.paper.btn_reload')}
              </Button>
              <Button variant="danger" size="sm" onClick={() => void overwrite()}>
                {t('pages.paper.btn_overwrite')}
              </Button>
            </div>
          }
        >
          {t('pages.literature.overview_conflict')}
        </Banner>
      )}
      {saveError !== null && !conflict && (
        <Banner tone="danger" title={t('pages.literature.overview_banner')}>
          {saveError}
        </Banner>
      )}

      <ReviewComparison projectId={projectId} archived={archived || saving}
        selected={selected} filters={filters} current={current} onInsert={value => {
          setMarkdown(previous => previous + (previous ? '\n\n' : '') + value + '\n')
          setDirty(true)
        }} />
      <Card
        title={t('pages.literature.tab_overview')}
        actions={
          <div className={styles.overviewModes}>
            <div className={styles.segmented} role="group" aria-label={t('pages.literature.overview_mode_label')}>
              {(['source', 'split', 'preview'] as const).map((entry) => (
                <button
                  key={entry}
                  type="button"
                  className={styles.segment}
                  aria-pressed={mode === entry}
                  onClick={() => setMode(entry)}
                >
                  {t(`pages.literature.overview_mode_${entry}`)}
                </button>
              ))}
            </div>
            {saving && <span className={styles.saveState}>{t('pages.paper.state_saving')}</span>}
            {!saving && savedAt !== null && (
              <span className={styles.saveState}>{t('pages.literature.overview_saved')}</span>
            )}
            {!saving && dirty && <span className={styles.saveState}>{t('pages.paper.state_unsaved')}</span>}
            <Button
              variant="primary"
              size="sm"
              disabled={archived || saving || !dirty}
              onClick={() => void save()}
            >
              {t('pages.literature.overview_save')}
            </Button>
          </div>
        }
      >
        <div className={mode === 'split' ? styles.editorGrid : styles.editorGridSingle}>
          {mode !== 'preview' && editorColumn}
          {mode !== 'source' && previewColumn}
        </div>
      </Card>

      <Card title={t('pages.literature.overview_refs')}>
        {refs.length === 0 ? (
          <p className={styles.subtle}>{t('pages.literature.overview_refs_empty')}</p>
        ) : (
          <ul className={styles.outcomeList}>
            {refs.map((href) => {
              const destination = rosDestination(href, projectId)
              return (
                <li key={href} className={styles.outcomeRow}>
                  <Badge tone="neutral">{href.split('/')[2] ?? ''}</Badge>
                  {destination === undefined ? (
                    <span className={styles.rosMissing}>{href}</span>
                  ) : (
                    <button type="button" className={styles.rosLink} onClick={() => openRef(href)}>
                      {href}
                    </button>
                  )}
                  {destination === undefined && (
                    <Badge tone="warning">{t('pages.literature.overview_ref_missing')}</Badge>
                  )}
                </li>
              )
            })}
          </ul>
        )}
      </Card>
    </div>
  )
}