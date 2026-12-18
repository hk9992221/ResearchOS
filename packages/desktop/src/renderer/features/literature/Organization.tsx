import { useId, useMemo, useState, type ReactNode } from 'react'
import { useMutation, useQuery } from '@tanstack/react-query'
import { Link } from 'react-router-dom'
import { routeHref } from '../../routes'
import type { OrganizePatch, PaperTag, ProjectPaper, ReadingStatus } from '@researchos/shared'

import { iconFor } from '../../app/icons'
import { LIGHT_PALETTE } from '../../design/contrast'
import { Banner, Button, IconButton, Modal, SelectField, TextInput } from '../../design/components'
import { useT, type Translations } from '../../i18n'
import { literatureApi } from './api'
import { paperDisplay } from './model'
import styles from './organization.module.css'

const states: ReadingStatus[] = ['unread', 'reading', 'read', 'studied']
/** New tags start in the accent color of the design tokens. */
const DEFAULT_TAG_COLOR: string = LIGHT_PALETTE['accent-default']

export const readingOptions = (t: Translations) =>
  states.map((value) => ({ value, label: t('pages.literature.reading_' + value) }))

export interface DialogProps {
  projectId: string
  archived: boolean
  onChanged: () => void
  onClose: () => void
}

/** All library edits keep their inputs open on a failed write. */
export function OrganizationDialog({ title, confirm, archived, disabled, danger, onSubmit, onChanged, onClose, children }:
  Omit<DialogProps, 'projectId'> & {
    title: string
    confirm?: string
    disabled?: boolean
    danger?: boolean
    onSubmit: () => Promise<unknown>
    children: ReactNode
  }) {
  const t = useT()
  const formId = useId()
  const { mutate, isPending, error } = useMutation({
    networkMode: 'always',
    mutationFn: onSubmit,
    onSuccess: () => {
      onChanged()
      onClose()
    }
  })
  const locked = archived || isPending
  return (
    <Modal open title={title} width={480} escapeCloses={!danger} onClose={() => { if (!isPending) onClose() }}
      footer={<>
        <Button disabled={isPending} onClick={onClose}>{t('pages.literature.btn_cancel')}</Button>
        <Button type="submit" form={formId} variant={danger ? 'danger' : 'primary'}
          disabled={archived || disabled} loading={isPending}>
          {confirm ?? t('pages.literature.save_folder')}
        </Button>
      </>}>
      <form id={formId} onSubmit={(event) => {
        event.preventDefault()
        if (!locked && !disabled) mutate()
      }}>
        <fieldset className={styles.form} disabled={locked}>
          {error && <Banner tone="danger">{error.message}</Banner>}
          {children}
        </fieldset>
      </form>
    </Modal>
  )
}

function VersionLink({ projectId, id }: { projectId: string; id: string }) {
  const version = useQuery({
    queryKey: ['literature', projectId, 'version', id],
    queryFn: () => literatureApi.paper(projectId, id),
    networkMode: 'always'
  })
  const href = routeHref('paper', { projectId, entityId: id })
  if (!href) return null
  return <Link to={href} className={styles.wrap}>{version.data?.title || id}</Link>
}

export function UnmergeDialog({ paper, ...props }: DialogProps & { paper: ProjectPaper }) {
  const t = useT()
  const [limit, setLimit] = useState(10)
  return (
    <OrganizationDialog {...props} title={t('pages.literature.versions', { count: (paper.versions?.length ?? 0) + 1 })}
      confirm={t('pages.literature.unmerge')} onSubmit={() => literatureApi.unmerge(props.projectId, paper.id)}>
      <div className={styles.versions}>
        {paper.versions?.slice(0, limit).map(id => <VersionLink key={id} projectId={props.projectId} id={id} />)}
        {(paper.versions?.length ?? 0) > limit &&
          <Button type="button" onClick={() => setLimit(limit + 10)}>{t('pages.literature.btn_next')}</Button>}
      </div>
      <p className={styles.wrap}>{t('pages.literature.unmerge_confirm', {
        title: paperDisplay(paper).title || t('pages.paper.untitled')
      })}</p>
    </OrganizationDialog>
  )
}

export function TagDot({ color }: { color: string }) {
  return <span className={styles.dot} style={{ backgroundColor: color }} aria-hidden />
}

const tagKey = (name: string) => name.trim().normalize('NFC').toLowerCase()

function tagOptions(tags: readonly PaperTag[], papers: readonly ProjectPaper[]) {
  const choices = new Map(tags.map((tag) => [tagKey(tag.name), tag]))
  const counts = new Map<string, number>()
  for (const paper of papers) {
    for (const tag of paper.tags ?? []) {
      const id = tagKey(tag.name)
      // A tag can have different colors on different papers.
      if (!counts.has(id)) choices.set(id, tag)
      counts.set(id, (counts.get(id) ?? 0) + 1)
    }
  }
  return { choices, counts }
}

interface TagChange {
  tag: PaperTag
  checked: boolean
}

export function OrganizePapersDialog({ papers, tags, ...props }: DialogProps & {
  papers: readonly ProjectPaper[]
  tags: readonly PaperTag[]
}) {
  const t = useT()
  const [name, setName] = useState('')
  const [color, setColor] = useState(DEFAULT_TAG_COLOR)
  const [changes, setChanges] = useState(new Map<string, TagChange>())
  const original = useMemo(() => tagOptions(tags, papers), [tags, papers])
  const choices = new Map(original.choices)
  for (const [id, change] of changes) choices.set(id, change.tag)

  const common = papers[0]?.readingStatus ?? 'unread'
  const initial = papers.every((paper) => (paper.readingStatus ?? 'unread') === common) ? common : ''
  const [status, setStatus] = useState<ReadingStatus | ''>(initial)
  const typedId = tagKey(name)
  const existing = choices.get(typedId)
  const candidate = existing ?? { name: name.trim(), color }
  const checked = (id: string) => changes.get(id)?.checked ?? original.counts.get(id) === papers.length
  const canAdd = !!typedId && !checked(typedId)
  const change = (tag: PaperTag, checked: boolean) =>
    setChanges((before) => new Map(before).set(tagKey(tag.name), { tag, checked }))

  const add = () => {
    if (!canAdd) return
    change(candidate, true)
    setName('')
  }

  // Include the final typed tag on Save and leave every untouched mixed tag alone.
  const pending = new Map(changes)
  if (canAdd) pending.set(typedId, { tag: candidate, checked: true })
  const addTags: PaperTag[] = []
  const removeTags: string[] = []
  for (const [id, { tag, checked }] of pending) {
    const count = original.counts.get(id) ?? 0
    if (checked && (count < papers.length || original.choices.get(id)?.color !== tag.color)) addTags.push(tag)
    if (!checked && count > 0) removeTags.push(tag.name)
  }
  const patch: OrganizePatch = {}
  if (status && status !== initial) patch.readingStatus = status
  if (addTags.length) patch.addTags = addTags
  if (removeTags.length) patch.removeTags = removeTags

  return (
    <OrganizationDialog {...props} title={t('pages.literature.edit_organization', { count: papers.length })}
      disabled={!Object.keys(patch).length}
      onSubmit={() => literatureApi.organize(props.projectId, papers.map(({ id }) => id), patch)}>
      <SelectField label={t('pages.literature.reading_status')} value={status}
        onChange={(value) => setStatus(value as ReadingStatus | '')}
        options={[
          ...(initial ? [] : [{ value: '', label: t('pages.literature.keep_status') }]),
          ...readingOptions(t)
        ]} />
      {choices.size > 0 && (
        <div className={styles.choices} role="group" aria-label={t('pages.literature.tags')}>
          {[...choices].map(([id, tag]) => {
            const count = original.counts.get(id) ?? 0
            const mixed = !changes.has(id) && count > 0 && count < papers.length
            const selected = checked(id)
            return (
              <div key={id} className={styles.choice} data-active={selected || mixed}>
                <label>
                  <input type="checkbox" checked={selected} aria-label={tag.name}
                    ref={(input) => { if (input) input.indeterminate = mixed }}
                    onChange={(event) => change(tag, event.target.checked)} />
                  <span className={styles.wrap}>{tag.name}</span>
                  {mixed && <small>{count}/{papers.length}</small>}
                </label>
                {selected ? (
                  <input type="color" className={styles.swatch} value={tag.color}
                    aria-label={t('pages.literature.change_tag_color', { name: tag.name })}
                    onChange={(event) => change({ ...tag, color: event.target.value }, true)} />
                ) : <TagDot color={tag.color} />}
              </div>
            )
          })}
        </div>
      )}
      <div className={styles.createTag}>
        <TextInput label={t('pages.literature.new_tag')} value={name} onChange={setName} maxLength={50}
          onKeyDown={(event) => {
            if (event.key !== 'Enter' || event.nativeEvent.isComposing) return
            event.preventDefault()
            add()
          }} />
        <input type="color" className={styles.color} aria-label={t('pages.literature.tag_color')}
          value={candidate.color} disabled={!!existing} onChange={(event) => setColor(event.target.value)} />
        <IconButton icon={iconFor('plus')} variant="secondary" label={t('pages.literature.add_tag')}
          disabled={!canAdd} onClick={add} />
      </div>
    </OrganizationDialog>
  )
}
