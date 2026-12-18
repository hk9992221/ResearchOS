import { useEffect, useState } from 'react'
import type { FilePapersRequest, PaperFolder } from '@researchos/shared'

import { iconFor } from '../../app/icons'
import { Banner, Button, IconButton, Modal, SelectField, TextInput } from '../../design/components'
import { useT } from '../../i18n'
import { pushToast } from '../../state/toasts'
import { literatureApi } from './api'
import styles from './literature.module.css'

type Scope = string | null | undefined
type Dialog = 'create' | 'edit' | 'delete'
const Folder = iconFor('projects')
const OpenFolder = iconFor('folderOpen')
const Books = iconFor('literature')
const Inbox = iconFor('inbox')
const dragType = 'application/x-researchos-papers'

export function folderTree(folders: readonly PaperFolder[]) {
  const children = new Map<string | null, PaperFolder[]>()
  for (const folder of folders) {
    const siblings = children.get(folder.parentId) ?? []
    siblings.push(folder)
    children.set(folder.parentId, siblings)
  }
  const paths = new Map<string, string>()
  const rows: Array<{ folder: PaperFolder; ancestors: string[]; path: string; branch: boolean }> = []
  const visit = (parent: string | null, ancestors: string[], prefix: string): void => {
    for (const folder of children.get(parent) ?? []) {
      if (paths.has(folder.id)) continue
      const path = prefix + folder.name
      paths.set(folder.id, path)
      const branch = children.has(folder.id)
      rows.push({ folder, path, ancestors, branch })
      if (branch) visit(folder.id, [...ancestors, folder.id], path + ' / ')
    }
  }
  visit(null, [], '')
  return { paths, rows }
}

type Tree = ReturnType<typeof folderTree>

interface Props {
  projectId: string
  tree: Tree
  scope: Scope
  onChanged: (scope: Scope) => void
}

const message = (error: unknown) => error instanceof Error ? error.message : String(error)

export function FolderNavigation(props: Props & {
  archived: boolean
  onSelect: (value: Scope) => void
  visibleIds: string[]
}): JSX.Element {
  const { projectId, scope, tree, archived, onSelect, onChanged, visibleIds } = props
  const t = useT()
  const [dialog, setDialog] = useState<Dialog | null>(null)
  const [collapsed, setCollapsed] = useState<Set<string>>(new Set())
  const [over, setOver] = useState<string | null>(null)
  const active = tree.rows.find((row) => row.folder.id === scope)
  useEffect(() => {
    if (!active) return
    setCollapsed((before) => {
      if (!active.ancestors.some((id) => before.has(id))) return before
      const next = new Set(before)
      for (const id of active.ancestors) next.delete(id)
      return next
    })
  }, [active])

  const drop = async (data: string, folderId: string): Promise<void> => {
    setOver(null)
    if (archived || !data) return
    try {
      const ids: unknown = JSON.parse(data)
      if (!Array.isArray(ids)) return
      const paperIds = visibleIds.filter((id) => ids.includes(id))
      if (!paperIds.length) return
      await literatureApi.filePapers({ projectId, folderId, action: 'add', paperIds })
      onChanged(scope)
      pushToast({ tone: 'success', title: t('pages.literature.filed', { count: paperIds.length }) })
    } catch (cause) {
      pushToast({ tone: 'error', title: message(cause) })
    }
  }

  return (
    <nav aria-label={t('pages.literature.folders')} className={styles.folderNav}>
      <div className={styles.folderBar}>
        <strong>{t('pages.literature.folders')}</strong>
        {active && (
          <>
            <IconButton size="sm" label={t('pages.literature.edit_folder')} icon={iconFor('edit')}
              disabled={archived} onClick={() => setDialog('edit')} />
            <IconButton size="sm" label={t('pages.literature.delete_folder')} icon={iconFor('trash')}
              disabled={archived} onClick={() => setDialog('delete')} />
          </>
        )}
        <IconButton size="sm" label={t('pages.literature.new_folder')} icon={iconFor('plus')}
          disabled={archived} onClick={() => setDialog('create')} />
      </div>
      <div className={styles.folderList}>
        <button type="button" className={styles.scope} aria-pressed={scope === undefined} onClick={() => onSelect(undefined)}>
          <Books size={15} />{t('pages.literature.all_papers')}
        </button>
        <button type="button" className={styles.scope} aria-pressed={scope === null} onClick={() => onSelect(null)}>
          <Inbox size={15} />{t('pages.literature.unfiled')}
        </button>
        {tree.rows.map(({ folder, ancestors, path, branch }) => {
          if (ancestors.some((id) => collapsed.has(id))) return null
          const { id, name, count } = folder
          const folded = collapsed.has(id)
          const Icon = id === scope || (branch && !folded) ? OpenFolder : Folder
          return (
            <div key={id} className={styles.folderRow} data-active={id === scope} data-drop={over === id}
              style={{ paddingInlineStart: `calc(var(--space-3) * ${Math.min(ancestors.length, 8)})` }}
              onDragOver={(event) => {
                if (archived || !event.dataTransfer.types.includes(dragType)) return
                event.preventDefault()
                event.dataTransfer.dropEffect = 'copy'
                setOver(id)
              }}
              onDragLeave={() => setOver(null)}
              onDrop={(event) => {
                event.preventDefault()
                void drop(event.dataTransfer.getData(dragType), id)
              }}>
              {branch ? (
                <IconButton size="sm" icon={iconFor(folded ? 'chevronRight' : 'chevronDown')}
                  label={t(folded ? 'pages.literature.expand_folder' : 'pages.literature.collapse_folder', { name })}
                  aria-expanded={!folded}
                  onClick={() => {
                    const next = new Set(collapsed)
                    if (folded) next.delete(id)
                    else {
                      next.add(id)
                      if (active?.ancestors.includes(id)) onSelect(id)
                    }
                    setCollapsed(next)
                  }} />
              ) : <span className={styles.leaf} />}
              <button type="button" title={path} aria-label={name} className={styles.folderButton}
                aria-pressed={id === scope} onClick={() => onSelect(id)}>
                <Icon size={15} /><span>{name}</span><small>{count}</small>
              </button>
            </div>
          )
        })}
      </div>
      {dialog && <FolderDialog {...props} mode={dialog} folder={active?.folder} onClose={() => setDialog(null)} />}
    </nav>
  )
}

function FolderDialog({ mode, tree, projectId, folder, onChanged, onClose, archived }: Props & {
  mode: Dialog
  folder?: PaperFolder
  onClose: () => void
  archived: boolean
}) {
  const t = useT()
  const creating = mode === 'create'
  const deleting = mode === 'delete'
  const [name, setName] = useState(creating ? '' : folder?.name ?? '')
  const [parent, setParent] = useState((creating ? folder?.id : folder?.parentId) ?? '')
  const [error, setError] = useState('')
  const [pending, setPending] = useState(false)
  const options = tree.rows.filter((row) => creating || !folder ||
    (row.folder.id !== folder.id && !row.ancestors.includes(folder.id)))
  const title = t(creating ? 'pages.literature.new_folder' : deleting
    ? 'pages.literature.delete_folder' : 'pages.literature.edit_folder')
  const save = async () => {
    if (pending || archived || (!deleting && !name.trim())) return
    setPending(true)
    try {
      if (creating) {
        const created = await literatureApi.createFolder(projectId, name.trim(), parent || null)
        onChanged(created.id)
      } else if (folder && deleting) {
        await literatureApi.deleteFolder(projectId, folder.id)
        onChanged(folder.parentId ?? undefined)
      } else if (folder) {
        await literatureApi.updateFolder(projectId, folder.id, name.trim(), parent || null)
        onChanged(folder.id)
      }
      onClose()
    } catch (cause) {
      setError(message(cause))
      setPending(false)
    }
  }
  return (
    <Modal open width={440} title={title} onClose={() => { if (!pending) onClose() }}
      footer={<>
        <Button variant="secondary" disabled={pending} onClick={onClose}>{t('pages.literature.btn_cancel')}</Button>
        <Button variant={deleting ? 'danger' : 'primary'} loading={pending} onClick={() => void save()}
          disabled={archived || (!deleting && !name.trim())}>
          {deleting ? title : t(creating ? 'pages.literature.create_folder' : 'pages.literature.save_folder')}
        </Button>
      </>}>
      <div className={styles.stack}>
        {error && <Banner tone="danger">{error}</Banner>}
        {deleting ? (
          <p>{t('pages.literature.delete_folder_confirm', { name: folder?.name ?? '' })}</p>
        ) : (
          <>
            <TextInput label={t('pages.literature.folder_name')} autoFocus maxLength={255} value={name}
              onChange={setName} onKeyDown={(event) => {
                if (event.key === 'Enter' && !event.nativeEvent.isComposing) void save()
              }} />
            <SelectField label={t('pages.literature.parent_folder')} value={parent} onChange={setParent}
              options={[{ value: '', label: t('pages.literature.library_root') },
                ...options.map((row) => ({ value: row.folder.id, label: row.path }))]} />
          </>
        )}
      </div>
    </Modal>
  )
}

export function FilePapersDialog({ projectId, tree, scope, paperIds, onChanged, onClose, archived }: Props & {
  paperIds: string[]
  onClose: () => void
  archived: boolean
}) {
  const t = useT()
  const [destination, setDestination] = useState(scope || tree.rows[0]?.folder.id || '')
  const [name, setName] = useState('')
  const createFirst = !tree.rows.length && !destination
  const [error, setError] = useState('')
  const [pending, setPending] = useState<FilePapersRequest['action'] | null>(null)
  const file = async (action: FilePapersRequest['action']) => {
    if (pending !== null || archived) return
    setPending(action)
    try {
      let target = action === 'remove' ? scope : destination
      if (createFirst && name.trim()) {
        const created = await literatureApi.createFolder(projectId, name.trim(), null)
        target = created.id
        setDestination(target)
        onChanged(scope)
      }
      if (!target) {
        setPending(null)
        return
      }
      await literatureApi.filePapers({ projectId, paperIds, folderId: target, action })
      onChanged(scope)
      onClose()
    } catch (cause) {
      setError(message(cause))
      setPending(null)
    }
  }
  const disabled = archived || pending !== null || (createFirst ? !name.trim() : !destination)
  return (
    <Modal open title={t('pages.literature.file_count', { count: paperIds.length })}
      width={540} onClose={() => { if (pending === null) onClose() }}
      footer={<div className={styles.folderActions}>
        {scope && <Button variant="ghost" disabled={pending !== null || archived} loading={pending === 'remove'}
          onClick={() => void file('remove')}>
          {t('pages.literature.remove_folder')}</Button>}
        <Button variant="secondary" disabled={pending !== null} onClick={onClose}>{t('pages.literature.btn_cancel')}</Button>
        {!createFirst && <Button variant="secondary" disabled={disabled} loading={pending === 'move'}
          onClick={() => void file('move')}>{t('pages.literature.move_here')}</Button>}
        <Button variant="primary" disabled={disabled} loading={pending === 'add'}
          onClick={() => void file('add')}>{t('pages.literature.add_here')}</Button>
      </div>}>
      <div className={styles.stack}>
        {error && <Banner tone="danger">{error}</Banner>}
        {createFirst ? (
          <TextInput label={t('pages.literature.folder_name')} autoFocus maxLength={255} value={name} onChange={setName} />
        ) : (
          <SelectField value={destination} onChange={setDestination} label={t('pages.literature.destination_folder')}
            options={tree.rows.map((row) => ({ value: row.folder.id, label: row.path }))}
            hint={t(scope ? 'pages.literature.move_remove_hint' : 'pages.literature.move_hint')} />
        )}
      </div>
    </Modal>
  )
}
