import { useState } from 'react'
import { useIsMutating, useMutation, useQuery } from '@tanstack/react-query'
import type { DuplicateGroup, ProjectPaper } from '@researchos/shared'

import { iconFor } from '../../app/icons'
import { Banner, Button, Modal, SelectField, Skeleton, Tabs } from '../../design/components'
import { useT } from '../../i18n'
import { literatureApi } from './api'
import { Discover, FileImport, Subscriptions } from './LibraryToolsEntries'
import { Metadata, paperDoi, paperTitle, type Drafts } from './LibraryToolsMetadata'
import { paperDisplay } from './model'
import styles from './libraryTools.module.css'

interface LibraryToolsProps {
  projectId: string
  archived: boolean
  folderId?: string
  selected: readonly ProjectPaper[]
  onChanged: () => void
}

export interface ToolProps extends Omit<LibraryToolsProps, 'archived'> {
  writeKey: readonly string[]
}

export function LibraryTools(props: LibraryToolsProps) {
  return <ToolLauncher key={props.projectId} {...props} />
}

const tabs = ['import', 'discover', 'metadata', 'duplicates', 'subscriptions', 'watches']

function ToolLauncher({ selected, archived, ...props }: LibraryToolsProps) {
  const t = useT()
  const [tab, setTab] = useState('import')
  // A library refresh after saving may clear the table's selection mid-review.
  const [papers, setPapers] = useState<readonly ProjectPaper[] | null>(null)
  const [drafts, setDrafts] = useState<Drafts>({})
  const writeKey = ['libraryTools', props.projectId]
  const saving = useIsMutating({ mutationKey: writeKey }) > 0
  const tools = { ...props, selected: papers ?? [], writeKey }
  const close = () => {
    if (saving) return
    setPapers(null)
    // On reopen only pending edits survive. Saved fields come from the refreshed list.
    setDrafts((all) => Object.fromEntries(Object.entries(all)
      .filter(([, draft]) => draft.edits || (draft.match ?? -1) >= 0)
      .map(([id, draft]) => [id, { ...draft, saved: undefined }])))
  }

  return (
    <>
      <Button size="sm" disabled={archived} aria-haspopup="dialog" onClick={() => {
        setPapers(selected)
        setTab(selected.length ? 'metadata' : 'import')
      }}>{t('libraryTools.title')}</Button>
      <Modal open={!archived && papers !== null} title={t('libraryTools.title')} width={760} onClose={close}
        escapeCloses={!saving}
        footer={<Button disabled={saving} onClick={close}>{t('pages.literature.btn_close')}</Button>}>
        <div className={styles.stack}>
          <div className={styles.tabs} aria-disabled={saving}>
            <Tabs label={t('libraryTools.title')} value={tab} onChange={(id) => { if (!saving) setTab(id) }}
              items={tabs.map((id) => ({ id, label: t('libraryTools.' + id) }))} />
          </div>
          <div role="tabpanel" aria-label={t('libraryTools.' + tab)} className={styles.pane}>
            {tab === 'import' && <FileImport {...tools} />}
            {tab === 'discover' && <Discover {...tools} drafts={drafts} />}
            {tab === 'metadata' && <Metadata {...tools} drafts={drafts} setDrafts={setDrafts} />}
            {tab === 'duplicates' && <Duplicates {...tools} />}
            {tab === 'subscriptions' && <Subscriptions {...tools} />}
            {tab === 'watches' && <Watches {...tools} />}
          </div>
        </div>
      </Modal>
    </>
  )
}

function Duplicates({ projectId, onChanged, writeKey }: ToolProps) {
  const t = useT()
  const [index, setIndex] = useState(0)
  const groups = useQuery({
    networkMode: 'always', queryKey: ['literature', projectId, 'duplicates'],
    queryFn: () => literatureApi.duplicates(projectId),
    staleTime: 0
  })
  const merge = useMutation({
    networkMode: 'always', mutationKey: writeKey,
    mutationFn: ({ id, others }: { id: string; others: string[] }) => literatureApi.merge(projectId, id, others),
    onSuccess: async () => {
      setIndex(0)
      await groups.refetch()
      onChanged()
    }
  })
  if (groups.isPending) return <Skeleton rows={3} />
  if (groups.isError) return (
    <Banner tone="danger" action={<Button size="sm" onClick={() => void groups.refetch()}>
      {t('pages.literature.btn_retry')}</Button>}>{groups.error.message}</Banner>
  )
  const active = groups.data[index] ? index : 0
  const group = groups.data[active]
  if (!group) return <p className={styles.empty}>{t('libraryTools.noDuplicates')}</p>

  return (
    <>
      <SelectField label={t('libraryTools.dupGroup')} disabled={merge.isPending}
        value={String(active)} onChange={(value) => { setIndex(Number(value)); merge.reset() }}
        options={groups.data.map(({ reason, papers }, i) => ({
          value: String(i), label: [i + 1, t('libraryTools.same_' + reason), papers[0] && paperTitle(papers[0])].join(' · ')
        }))} />
      <p className={styles.hint}>{t('libraryTools.duplicateInfo')}</p>
      <VersionGroup key={group.papers.map((paper) => paper.id).join(',')} group={group}
        busy={merge.isPending} onMerge={(id, others) => merge.mutate({ id, others })} />
      {merge.error && <Banner tone="danger">{merge.error.message}</Banner>}
    </>
  )
}

function VersionGroup({ group, busy, onMerge }: {
  group: DuplicateGroup
  busy: boolean
  onMerge: (id: string, others: string[]) => void
}) {
  const t = useT()
  const [primary, setPrimary] = useState(group.papers[0]?.id ?? '')
  const [excluded, setExcluded] = useState<string[]>([])
  const others = group.papers.map((paper) => paper.id).filter((id) => id !== primary && !excluded.includes(id))

  return (
    <>
      <div className={styles.list}>
        {group.papers.map((paper) => {
          const { authors, year, venue } = paperDisplay(paper)
          const title = paperTitle(paper)
          const { id } = paper
          return (
            <div className={styles.row} key={id}>
              <input type="checkbox" aria-label={t('libraryTools.include') + ' · ' + title}
                checked={!excluded.includes(id)} disabled={busy || id === primary}
                onChange={(event) => setExcluded(event.target.checked
                  ? excluded.filter((value) => value !== id) : [...excluded, id])} />
              <div className={styles.grow}>
                <div className={styles.title}>{title}</div>
                <div className={styles.hint}>{[authors, year, venue, paperDoi(paper)].filter(Boolean).join(' · ')}</div>
                <div className={styles.hint}>{paper.filePath || paper.zoteroKey || id}</div>
              </div>
              <label className={styles.inline}>
                <input type="radio" name="primary" checked={primary === id} disabled={busy}
                  aria-label={t('libraryTools.primary') + ' · ' + title}
                  onChange={() => {
                    setPrimary(id)
                    setExcluded(excluded.filter((value) => value !== id))
                  }} />
                {t('libraryTools.primary')}
              </label>
            </div>
          )
        })}
      </div>
      <div className={styles.end}>
        <Button variant="primary" aria-busy={busy} disabled={busy || !others.length}
          onClick={() => onMerge(primary, others)}>
          {t(busy ? 'libraryTools.working' : 'libraryTools.merge', { count: others.length + 1 })}
        </Button>
      </div>
    </>
  )
}

function Watches({ projectId, writeKey, onChanged }: ToolProps) {
  const t = useT()
  const list = useQuery({
    networkMode: 'always', queryKey: ['literature', projectId, 'watches'],
    queryFn: () => literatureApi.watches(projectId),
    staleTime: 0
  })
  const watch = useMutation({
    networkMode: 'always', mutationKey: writeKey,
    mutationFn: async (id?: string) => {
      if (id) await literatureApi.unwatch(projectId, id)
      else if (!await literatureApi.watch(projectId)) return
      await list.refetch()
      onChanged()
    }
  })
  const busy = watch.isPending
  return (
    <>
      <div className={styles.bar}>
        <p className={styles.grow}>{t('libraryTools.watchInfo')}</p>
        <Button icon={iconFor('folderOpen')} variant="primary" disabled={busy} aria-busy={busy}
          onClick={() => watch.mutate(undefined)}>
          {t(busy ? 'libraryTools.working' : 'libraryTools.watch')}
        </Button>
      </div>
      {watch.error && <Banner tone="danger">{watch.error.message}</Banner>}
      {list.isPending ? <Skeleton rows={2} /> : list.isError ? (
        <Banner tone="danger" action={<Button size="sm" onClick={() => void list.refetch()}>
          {t('pages.literature.btn_retry')}</Button>}>{list.error.message}</Banner>
      ) : list.data.length ? (
        <div className={styles.list}>
          {list.data.map(({ id, name, error }) => (
            <div className={styles.row} key={id}>
              <div className={styles.grow}>
                <span className={styles.title}>{name}</span>
                {error && <div className={styles.error}>{error}</div>}
              </div>
              <Button size="sm" disabled={busy} onClick={() => watch.mutate(id)}>
                {t('libraryTools.unwatch')}
              </Button>
            </div>
          ))}
        </div>
      ) : <p className={styles.empty}>{t('libraryTools.noWatches')}</p>}
    </>
  )
}
