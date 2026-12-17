import { useState, type ReactNode } from 'react'
import { hashKey } from '@tanstack/react-query'
import type { LibraryOrganization, PaperFilters, PaperTag } from '@researchos/shared'

import { iconFor } from '../../app/icons'
import { Button, IconButton, SelectField, TextInput } from '../../design/components'
import { useT } from '../../i18n'
import { literatureApi } from './api'
import { OrganizationDialog, readingOptions, type DialogProps } from './Organization'
import styles from './organization.module.css'

const Search = iconFor('search')
const Close = iconFor('close')
type SmartFolder = LibraryOrganization['smartFolders'][number]
export type FilterInput = Omit<PaperFilters, 'year' | 'folderId'> & { year?: string }

export function validYear(value?: string) {
  return !value || /^[1-9]\d{3}$/.test(value)
}

export function paperFilters({ year, q, author, ...rest }: FilterInput, folderId?: string | null): PaperFilters {
  return {
    ...rest,
    ...(folderId === undefined ? {} : { folderId }),
    ...(q?.trim() ? { q: q.trim() } : {}),
    ...(author?.trim() ? { author: author.trim() } : {}),
    ...(year ? { year: Number(year) } : {})
  }
}

export function FilterBar({ draft, onChange, tags, canSave, onSave, children }: {
  draft: FilterInput
  onChange: (draft: FilterInput, debounce?: boolean) => void
  tags: readonly PaperTag[]
  canSave: boolean
  onSave: () => void
  children: ReactNode
}) {
  const t = useT()
  const [expanded, setExpanded] = useState(!validYear(draft.year))
  const update = <K extends keyof FilterInput>(key: K, input: FilterInput[K] | '', debounce = false) => {
    const next = { ...draft }
    if (input === '' || input === undefined) delete next[key]
    else next[key] = input
    onChange(next, debounce)
  }

  const readings = readingOptions(t)
  const copies = [
    { value: 'ok', label: t('pages.literature.copy_present') },
    { value: 'missing', label: t('pages.literature.copy_missing') }
  ]
  const notes = [
    { value: 'with', label: t('pages.literature.note_present') },
    { value: 'without', label: t('pages.literature.note_absent') }
  ]
  const sources = [
    { value: 'ok', label: t('pages.literature.source_present') },
    { value: 'missing', label: t('pages.literature.source_missing') },
    { value: 'unreadable', label: t('pages.literature.source_unreadable') }
  ]
  const tagNames = new Set(tags.map(({ name }) => name))
  // A saved search can outlive its last matching paper.
  if (draft.tag) tagNames.add(draft.tag)
  const any = { value: '', label: t('pages.literature.filter_any') }
  const note = draft.hasNote === undefined ? '' : draft.hasNote ? 'with' : 'without'
  const chips: Partial<Record<keyof FilterInput, string>> = {
    author: draft.author,
    year: draft.year,
    tag: draft.tag,
    readingStatus: readings.find(({ value }) => value === draft.readingStatus)?.label,
    fileState: copies.find(({ value }) => value === draft.fileState)?.label,
    hasNote: notes.find(({ value }) => value === note)?.label,
    sourceState: sources.find(({ value }) => value === draft.sourceState)?.label
  }
  const invalid = !validYear(draft.year)
  return (
    <>
      <div className={styles.toolbar}>
        <div className={styles.search}>
          <TextInput label={t('pages.literature.field_search')} hideLabel value={draft.q ?? ''}
            placeholder={t('pages.literature.field_search_hint')}
            onChange={(q) => update('q', q, true)} />
        </div>
        <Button icon={iconFor(expanded ? 'chevronUp' : 'chevronDown')} aria-expanded={expanded}
          onClick={() => setExpanded(!expanded)} disabled={invalid}>
          {t('pages.literature.filters')}
        </Button>
        {children}
      </div>
      {expanded && (
        <div className={styles.filters}>
          <TextInput label={t('pages.literature.filter_author')} value={draft.author ?? ''} maxLength={512}
            onChange={(author) => update('author', author, true)} />
          <TextInput label={t('pages.literature.col_year')} value={draft.year ?? ''} inputMode="numeric"
            maxLength={4} onChange={(year) => update('year', year, true)}
            error={invalid ? t('pages.literature.invalid_year') : undefined} />
          <SelectField label={t('pages.literature.filter_tag')} value={draft.tag ?? ''}
            options={[any, ...[...tagNames].map((value) => ({ value, label: value }))]}
            onChange={(value) => update('tag', value)} />
          <SelectField label={t('pages.literature.reading_status')} value={draft.readingStatus ?? ''}
            options={[any, ...readings]} onChange={(value) => update('readingStatus', value as FilterInput['readingStatus'])} />
          <SelectField label={t('pages.literature.filter_file_state')} value={draft.fileState ?? ''}
            options={[any, ...copies]} onChange={(value) => update('fileState', value as FilterInput['fileState'])} />
          <SelectField label={t('pages.literature.filter_note')} value={note}
            options={[any, ...notes]} onChange={(value) => update('hasNote', value === '' ? '' : value === 'with')} />
          <SelectField label={t('pages.literature.filter_source')} value={draft.sourceState ?? ''}
            options={[any, ...sources]} onChange={(value) => update('sourceState', value as FilterInput['sourceState'])} />
        </div>
      )}
      {!!Object.keys(draft).length && (
        <div className={styles.tokens}>
          {!expanded && Object.entries(chips).map(([key, value]) => value && (
            <button key={key} type="button" className={styles.chip} title={value}
              aria-label={t('pages.literature.remove_filter', { value })}
              onClick={() => update(key as keyof FilterInput, '')}>
              <span>{value}</span><Close size={12} />
            </button>
          ))}
          <Button size="sm" variant="ghost" onClick={() => onChange({})}>{t('pages.literature.clear_filters')}</Button>
          <Button size="sm" className={styles.save} icon={iconFor('plus')} disabled={!canSave} onClick={onSave}>
            {t('pages.literature.save_smart')}
          </Button>
        </div>
      )}
    </>
  )
}

export function SmartFolders({ folders, filters, archived, onApply, onDelete }: {
  folders: readonly SmartFolder[]
  filters: PaperFilters
  archived: boolean
  onApply: (filters: PaperFilters) => void
  onDelete: (folder: SmartFolder) => void
}) {
  const t = useT()
  if (!folders.length) return null
  const active = hashKey([filters])
  return (
    <nav className={styles.smart} aria-label={t('pages.literature.smart_folders')}>
      <strong>{t('pages.literature.smart_folders')}</strong>
      {folders.map((folder) => (
        <div className={styles.smartRow} key={folder.id}>
          <button type="button" title={folder.name} aria-pressed={active === hashKey([folder.filters])}
            onClick={() => onApply(folder.filters)}>
            <Search size={15} /><span>{folder.name}</span>
          </button>
          <IconButton icon={iconFor('trash')} size="sm" disabled={archived}
            label={t('pages.literature.delete_smart_named', { name: folder.name })} onClick={() => onDelete(folder)} />
        </div>
      ))}
    </nav>
  )
}

export function SmartFolderDialog({ folder, filters, ...props }: DialogProps & {
  folder?: SmartFolder
  filters: PaperFilters
}) {
  const t = useT()
  const [name, setName] = useState('')
  if (folder) {
    const title = t('pages.literature.delete_smart')
    return (
      <OrganizationDialog {...props} danger title={title} confirm={title}
        onSubmit={() => literatureApi.deleteSmart(props.projectId, folder.id)}>
        <p className={styles.wrap}>{t('pages.literature.delete_smart_confirm', { name: folder.name })}</p>
      </OrganizationDialog>
    )
  }
  return (
    <OrganizationDialog {...props} title={t('pages.literature.save_smart')} disabled={!name.trim()}
      onSubmit={() => literatureApi.saveSmart(props.projectId, name.trim(), filters)}>
      <TextInput autoFocus label={t('pages.literature.folder_name')} value={name} onChange={setName} maxLength={80} />
    </OrganizationDialog>
  )
}
