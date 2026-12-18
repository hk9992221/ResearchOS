import { useEffect, useRef, useState, type Dispatch, type SetStateAction } from 'react'
import { useMutation } from '@tanstack/react-query'
import type { Citation, ProjectPaper } from '@researchos/shared'

import { iconFor } from '../../app/icons'
import { Banner, Button, SelectField, TextInput } from '../../design/components'
import { useT } from '../../i18n'
import { literatureApi } from './api'
import type { ToolProps } from './LibraryTools'
import { paperDisplay } from './model'
import styles from './libraryTools.module.css'

const BATCH_SIZE = 20
type Fields = Record<Exclude<keyof Citation, 'publishedDate'>, string>

interface Draft {
  saved?: Citation
  matches?: Citation[]
  error?: string
  match?: number
  edits?: Partial<Fields>
}

export type Drafts = Record<string, Draft>

function text(value: unknown): string {
  return typeof value === 'string' || typeof value === 'number' ? String(value).trim() : ''
}

export function paperDoi({ metadata }: ProjectPaper) {
  return text(metadata.DOI) || text(metadata.doi)
}

export function paperTitle(paper: ProjectPaper) {
  return paperDisplay(paper).title || paper.filePath || paper.zoteroKey || paper.id
}

export function paperOptions(papers: readonly ProjectPaper[], drafts: Drafts, status?: (draft?: Draft) => string) {
  const counts = new Map<string, number>()
  const titles = papers.map((paper) => {
    const title = drafts[paper.id]?.saved?.title || paperTitle(paper)
    counts.set(title, 1 + (counts.get(title) ?? 0))
    return title
  })
  return papers.map((paper, index) => {
    const title = titles[index]!
    const source = (counts.get(title) ?? 0) > 1
      ? paper.filePath?.split(/[\\/]/u).pop() || paper.zoteroKey || paper.id : ''
    return { value: paper.id, label: [status?.(drafts[paper.id]), source, title].filter(Boolean).join(' · ') }
  })
}

function authorNames({ creators, authors }: ProjectPaper['metadata']): string[] {
  if (!Array.isArray(creators)) return Array.isArray(authors)
    ? authors.map(text).filter(Boolean) : [text(authors)].filter(Boolean)
  return creators.map((person) => {
    if (!person || typeof person !== 'object' || Array.isArray(person)) return text(person)
    if (person.creatorType && person.creatorType !== 'author') return ''
    return text(person.name) || [text(person.lastName), text(person.firstName)].filter(Boolean).join(', ')
  }).filter(Boolean)
}

function fromPaper(paper: ProjectPaper): Citation {
  const meta = paper.metadata
  const { title, year, venue } = paperDisplay(paper)
  const extraKey = text(meta.extra).match(/^[ \t]*citation key:[ \t]*(\S+)[ \t]*$/imu)?.[1]
  return {
    title, year: year ?? (Number(meta.year) || undefined), venue: venue || text(meta.proceedingsTitle),
    authors: authorNames(meta), doi: paperDoi(paper), url: text(meta.url),
    citationKey: text(meta.citationKey) || text(meta.citekey) || extraKey,
    itemType: text(meta.itemType), volume: text(meta.volume), issue: text(meta.issue),
    pages: text(meta.pages), abstract: text(meta.abstractNote) || text(meta.abstract),
    references: Array.isArray(meta.references) ? meta.references.map(text).filter(Boolean) : []
  }
}

// The preview combines the current entry with a candidate. Only typed fields
// are pinned, so switching candidates or receiving a late reply keeps edits.
function preview(original: Citation, draft: Draft): Fields {
  const match = draft.matches?.[draft.match ?? -1]
  return {
    title: match?.title || original.title,
    authors: (match?.authors.length ? match.authors : original.authors).join('; '),
    year: text(match?.year ?? original.year),
    doi: match?.doi || original.doi || '',
    venue: match?.venue || original.venue || '',
    url: match?.url || original.url || '',
    citationKey: original.citationKey || match?.citationKey || '',
    itemType: match?.itemType || original.itemType || '',
    volume: match?.volume || original.volume || '',
    issue: match?.issue || original.issue || '',
    pages: match?.pages || original.pages || '',
    abstract: match?.abstract || original.abstract || '',
    references: (match?.references?.length ? match.references : original.references ?? []).join('\n'),
    ...draft.edits
  }
}

function toEntry(fields: Fields): Citation {
  const { year, authors, references, ...values } = fields
  return {
    ...values, title: fields.title.trim(),
    year: year ? Number(year) : undefined,
    authors: authors.split(/[;；\n]/u).map(text).filter(Boolean),
    references: references.split('\n').map(text).filter(Boolean)
  }
}

export function Metadata({ selected, projectId, onChanged, writeKey, drafts, setDrafts }: ToolProps & {
  drafts: Drafts
  setDrafts: Dispatch<SetStateAction<Drafts>>
}) {
  const t = useT()
  const [current, setCurrent] = useState(selected[0]?.id ?? '')
  const [progress, setProgress] = useState<{ index: number; total: number } | null>(null)
  const task = useRef<AbortController | null>(null)
  useEffect(() => () => task.current?.abort(), [])

  function patch(id: string, changes: Partial<Draft>) {
    setDrafts((all) => ({ ...all, [id]: { ...all[id], ...changes } }))
  }

  const save = useMutation({
    networkMode: 'always', mutationKey: writeKey,
    mutationFn: async (entry: Citation) => {
      const { updated } = await literatureApi.updateEntry(projectId, current, entry)
      if (!updated) throw new Error(t('libraryTools.notSaved'))
      return entry
    },
    onSuccess: (entry) => {
      setDrafts((all) => ({ ...all, [current]: { saved: entry } }))
      onChanged()
    }
  })

  async function lookup(papers: ProjectPaper[]) {
    if (progress || save.isPending) return
    const controller = new AbortController()
    task.current = controller
    for (const [index, paper] of papers.entries()) {
      if (controller.signal.aborted) return
      setProgress({ index: index + 1, total: papers.length })
      try {
        const matches = await literatureApi.metadata(projectId, paper.id)
        if (!controller.signal.aborted) patch(paper.id, { matches, match: matches.length ? 0 : -1, error: undefined })
      } catch (cause) {
        if (!controller.signal.aborted) patch(paper.id, { error: cause instanceof Error ? cause.message : String(cause) })
      }
    }
    if (!controller.signal.aborted) setProgress(null)
  }

  const paper = selected.find(({ id }) => id === current)
  if (!paper) return <p className={styles.empty}>{t('libraryTools.noSelection')}</p>
  const unsent = selected.filter(({ id }) => !drafts[id]?.matches && !drafts[id]?.error && !drafts[id]?.saved)
    .slice(0, BATCH_SIZE)
  const draft = drafts[current] ?? {}
  const original = draft.saved ?? fromPaper(paper)
  const fields = preview(original, draft)
  const badYear = !!fields.year && !/^[1-9]\d{3}$/u.test(fields.year)
  const dirty = !!draft.edits || (draft.match ?? -1) >= 0
  const edit = (key: keyof Fields, value: string) => patch(current, { edits: { ...draft.edits, [key]: value } })
  const input = (key: keyof Fields) => (
    <TextInput key={key} label={t('libraryTools.' + (key === 'title' ? 'paperTitle' : key))}
      value={fields[key]} onChange={(value) => edit(key, value)} disabled={save.isPending}
      placeholder={key === 'authors' ? t('libraryTools.authorHint') : undefined}
      error={key === 'year' && badYear ? t('libraryTools.badYear') : undefined} />
  )

  function status(item?: Draft): string {
    if (item?.edits) return t('libraryTools.edited')
    if (item?.error) return t('libraryTools.unavailable')
    if (item?.matches) return t('libraryTools.hasMatches', { count: item.matches.length })
    return item?.saved ? t('libraryTools.saved') : ''
  }

  return (
    <>
      <div className={styles.bar}>
        <div className={styles.grow}>
          <SelectField label={t('libraryTools.paper')} value={current} disabled={save.isPending}
            options={paperOptions(selected, drafts, status)}
            onChange={(id) => { setCurrent(id); save.reset() }} />
        </div>
        {progress ? (
          <div className={styles.inline}>
            <span role="status">{t('libraryTools.lookupProgress', progress)}</span>
            <Button onClick={() => { task.current?.abort(); setProgress(null) }}>{t('libraryTools.stop')}</Button>
          </div>
        ) : (
          <>
            <Button disabled={save.isPending} icon={iconFor('search')} onClick={() => void lookup([paper])}>
              {t('libraryTools.lookup')}
            </Button>
            {selected.length > 1 && unsent.length > 0 && (
              <Button disabled={save.isPending} onClick={() => void lookup(unsent)}>
                {t('libraryTools.batch', { count: unsent.length })}
              </Button>
            )}
          </>
        )}
      </div>
      <p className={styles.hint}>{t('libraryTools.privacy')}</p>
      {draft.error && <Banner tone="danger">{draft.error}</Banner>}
      {draft.matches && (draft.matches.length ? (
        <SelectField label={t('libraryTools.match')} value={String(draft.match)} disabled={save.isPending}
          onChange={(value) => patch(current, { match: Number(value) })}
          options={[
            { value: '-1', label: t('libraryTools.original') + ' · ' + original.title },
            ...draft.matches.map((item, index) => ({
              value: String(index),
              label: [item.year, item.doi, item.title].filter(Boolean).join(' · ')
            }))
          ]} />
      ) : <p className={styles.hint}>{t('libraryTools.lookupMiss')}</p>)}
      {input('title')}
      <div className={styles.byline}>{input('authors')}{input('year')}</div>
      <div className={styles.fields}>
        {input('venue')}{input('doi')}{input('citationKey')}
      </div>
      <details className={styles.details}>
        <summary>{t('libraryTools.more')}</summary>
        <div className={styles.stack}>
          <div className={styles.fields}>{input('itemType')}{input('volume')}{input('issue')}{input('pages')}</div>
          {input('url')}
          {(['abstract', 'references'] as const).map((key) => (
            <label key={key} className={styles.field}>
              {t(key === 'abstract' ? 'libraryTools.abstract' : 'libraryTools.referenceList')}
              <textarea rows={3} value={fields[key]} disabled={save.isPending}
                onChange={(event) => edit(key, event.target.value)} />
            </label>
          ))}
        </div>
      </details>
      {save.error && <Banner tone="danger">{save.error.message}</Banner>}
      <div className={styles.end}>
        <span className={styles.hint} role="status">
          {t(draft.saved && !dirty ? 'libraryTools.saved' : 'libraryTools.scope')}
        </span>
        {draft.edits && (
          <Button variant="ghost" disabled={save.isPending} onClick={() => {
            patch(current, { edits: undefined })
            save.reset()
          }}>{t('libraryTools.discard')}</Button>
        )}
        <Button variant="primary" disabled={!dirty || !fields.title.trim() || badYear || save.isPending || !!progress}
          aria-busy={save.isPending} onClick={() => save.mutate(toEntry(fields))}>
          {t(save.isPending ? 'libraryTools.working' : 'libraryTools.save')}
        </Button>
      </div>
    </>
  )
}
