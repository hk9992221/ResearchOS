/**
 * The project's papers table. Selection is keyed by paper id and the header
 * checkbox reflects the page (select-on-page), matching the Go table's
 * tri-state behaviour. Every action is a hook the page wires to navigation or
 * the unlink dialog; this component writes nothing.
 */

import { useEffect, useMemo, useRef, useState } from 'react'

import { Pin } from 'lucide-react'
import type { ProjectPaper } from '@researchos/shared'

import { Attachments } from '../paper/Attachments'
import { Badge, IconButton, Modal } from '../../design/components'
import { iconFor } from '../../app/icons'
import { useT } from '../../i18n'
import { readStorage } from '../../lib/storage'
import { useWorkspaceRoot } from '../../lib/work-resume'
import { TagDot } from './Organization'
import { paperDisplay } from './model'
import styles from './literature.module.css'

const Edit = iconFor('edit')

function lastPage(root: string | null, projectId: string, paperId: string): number | undefined {
  if (!root) return
  const key = 'researchos.pdf.v1:' + JSON.stringify([root, projectId, paperId])
  try {
    const saved = JSON.parse(readStorage(key) ?? 'null')
    if (saved && Number.isFinite(Date.parse(saved.at)) && Number.isSafeInteger(saved.page) && saved.page > 0) {
      return saved.page
    }
  } catch {
    // A damaged progress record must not hide the paper.
  }
}

export interface ProjectPapersTableProps {
  readonly projectId: string
  readonly papers: readonly ProjectPaper[]
  readonly selected: ReadonlyMap<string, ProjectPaper>
  readonly onToggle: (paper: ProjectPaper) => void
  readonly selectionDisabled?: boolean
  readonly onTogglePage: (selected: boolean) => void
  readonly onOpenPaper: (paper: ProjectPaper) => void
  readonly onOpenPdf: (paper: ProjectPaper) => void
  readonly onEdit?: (paper: ProjectPaper) => void
  readonly onUnmerge: (paper: ProjectPaper) => void
  readonly onUnlink: (paper: ProjectPaper) => void
  readonly archived: boolean
  readonly folderPaths: ReadonlyMap<string, string>
  readonly onPin: (paper: ProjectPaper) => void
  readonly onFile: (paperId: string) => void
}

function PageCheckbox({
  checked,
  indeterminate,
  disabled,
  label,
  onChange
}: {
  readonly checked: boolean
  readonly indeterminate: boolean
  readonly disabled: boolean
  readonly label: string
  readonly onChange: (checked: boolean) => void
}): JSX.Element {
  const ref = useRef<HTMLInputElement>(null)
  useEffect(() => {
    if (ref.current !== null) ref.current.indeterminate = indeterminate
  }, [indeterminate])
  return (
    <input
      ref={ref}
      disabled={disabled}
      type="checkbox"
      className={styles.checkbox}
      aria-label={label}
      checked={checked}
      onChange={(event) => onChange(event.target.checked)}
    />
  )
}

export function ProjectPapersTable({
  projectId,
  papers,
  selected,
  onToggle,
  onTogglePage,
  selectionDisabled = false,
  onOpenPaper,
  onOpenPdf,
  onEdit,
  onUnmerge,
  archived,
  folderPaths,
  onPin,
  onFile,
  onUnlink
}: ProjectPapersTableProps): JSX.Element {
  const t = useT()
  const [filesFor, setFilesFor] = useState('')
  const root = useWorkspaceRoot()
  const progress = useMemo(() => new Map(papers.map(({ id }) => [id, lastPage(root, projectId, id)])),
    [papers, projectId, root])
  const selectedOnPage = papers.filter((paper) => selected.has(paper.id)).length
  const allSelected = papers.length > 0 && selectedOnPage === papers.length
  const someSelected = selectedOnPage > 0 && !allSelected

  return (
    <div className={styles.tableWrap}>
      <table className={styles.table} aria-label={t('pages.literature.card_project')}>
        <thead>
          <tr>
            <th className={styles.checkCell}>
              <PageCheckbox
                disabled={selectionDisabled}
                checked={allSelected}
                indeterminate={someSelected}
                label={t('pages.literature.select_all_page')}
                onChange={onTogglePage}
              />
            </th>
            <th>{t('pages.literature.col_title')}</th>
            <th>{t('pages.literature.col_creators')}</th>
            <th>{t('pages.literature.col_year')}</th>
            <th>{t('pages.literature.col_copy')}</th>
            <th>{t('pages.literature.col_note')}</th>
            <th aria-label={t('pages.literature.col_state')} />
          </tr>
        </thead>
        <tbody>
          {papers.map((paper) => {
            const display = paperDisplay(paper)
            const title = display.title || t('pages.paper.untitled')
            const page = progress.get(paper.id)
            const status = paper.readingStatus ?? 'unread'
            const tags = paper.tags ?? []
            const versions = (paper.versions?.length ?? 0) + 1
            const checked = selected.has(paper.id)
            const paths = paper.folderIds?.map((id) => folderPaths.get(id)).filter(Boolean).join(' · ')
            const missing = paper.fileState === 'missing' || paper.broken
            const canRead = !missing && !!paper.filePath
            const open = () => canRead ? onOpenPdf(paper) : onOpenPaper(paper)
            const entryOnly = !paper.filePath && paper.zoteroLibraryId === 'local' && paper.zoteroKey.startsWith('ref_')
            return (
              <tr key={paper.id} className={styles.row}
                draggable={!archived}
                onClick={(event) => {
                  if (event.defaultPrevented || (event.target as Element).closest('button, input, a, label')) return
                  const selection = window.getSelection()
                  if (selection && !selection.isCollapsed && selection.containsNode(event.currentTarget, true)) return
                  open()
                }}
                onDragStart={(event) => {
                  const ids = checked ? [...selected.keys()] : [paper.id]
                  event.dataTransfer.setData('application/x-researchos-papers', JSON.stringify(ids))
                  event.dataTransfer.effectAllowed = 'copy'
                }}>
                <td className={styles.checkCell}>
                  <input
                    type="checkbox"
                    className={styles.checkbox}
                    aria-label={display.title === '' ? paper.id : display.title}
                    disabled={selectionDisabled}
                    checked={checked}
                    onChange={() => onToggle(paper)}
                  />
                </td>
                <td>
                  <div className={styles.titleCell}>
                    <button
                      type="button"
                      className={styles.titleButton}
                      title={title}
                      onClick={open}
                    >
                      {title}
                    </button>
                    <div className={styles.details}>
                      <button type="button" className={styles.organize} disabled={archived || !onEdit}
                        aria-label={t('pages.literature.edit_paper_tags', { title })}
                        aria-description={[t('pages.literature.reading_' + status), ...tags.map((tag) => tag.name)].join(' · ')}
                        title={t('pages.literature.tags_and_reading')} onClick={() => onEdit?.(paper)}>
                        <span className={styles.reading} data-status={status}>
                          {t('pages.literature.reading_' + status)}
                          {!archived && <Edit size={12} aria-hidden />}
                        </span>
                        {tags.slice(0, 3).map((tag) => (
                          <span key={tag.name} title={tag.name} className={styles.tag}>
                            <TagDot color={tag.color} /><span>{tag.name}</span>
                          </span>
                        ))}
                        {tags.length > 3 && <span title={tags.slice(3).map((tag) => tag.name).join(' · ')}>
                          +{tags.length - 3}
                        </span>}
                      </button>
                      {page && (
                        <button type="button" disabled={!canRead}
                          title={t('pages.literature.btn_open_pdf')} onClick={() => onOpenPdf(paper)}>
                          {t('pages.literature.last_page', { page })}
                        </button>
                      )}
                      {versions > 1 && (
                        <button type="button" disabled={archived} title={t('pages.literature.unmerge')}
                          onClick={() => onUnmerge(paper)}>
                          {t('pages.literature.versions', { count: versions })}
                        </button>
                      )}
                    </div>
                    {paths && <span className={styles.paperFolders} title={paths}>{paths}</span>}
                    {paper.sourceState !== 'ok' && (
                      <span className={styles.subtle}>
                        {t(
                          paper.sourceState === 'missing'
                            ? 'pages.literature.source_missing'
                            : 'pages.literature.source_unreadable'
                        )}
                      </span>
                    )}
                  </div>
                </td>
                <td className={styles.subtle}><span className={styles.authors} title={display.authors}>{display.authors}</span></td>
                <td className={styles.subtle}>{display.year ?? ''}</td>
                <td>
                  <div className={styles.badges}>
                    <Badge tone={entryOnly ? 'neutral' : missing ? 'warning' : 'success'}>
                      {t(entryOnly ? 'pages.literature.metadata_only'
                        : missing ? 'pages.literature.copy_missing' : 'pages.literature.copy_present')}
                    </Badge>
                  </div>
                </td>
                <td>
                  <Badge tone={paper.noteId === null ? 'neutral' : 'info'}>
                    {t(
                      paper.noteId === null
                        ? 'pages.literature.note_absent'
                        : 'pages.literature.note_present'
                    )}
                  </Badge>
                </td>
                <td>
                  <div className={styles.actions}>
                    <IconButton
                      icon={Pin}
                      size="sm"
                      active={!!paper.pinned}
                      aria-pressed={!!paper.pinned}
                      label={t(paper.pinned ? 'pages.literature.unpin' : 'pages.literature.pin', { title })}
                      tooltip={t(paper.pinned ? 'pages.literature.unpin_action' : 'pages.literature.pin_action')}
                      disabled={archived || selectionDisabled}
                      onClick={() => onPin(paper)}
                    />
                    <IconButton
                      icon={iconFor('info')}
                      label={t('pages.literature.btn_open_paper')}
                      size="sm"
                      onClick={() => onOpenPaper(paper)}
                    />
                    <IconButton
                      icon={iconFor('fileText')}
                      label={t('pages.literature.btn_open_pdf')}
                      size="sm"
                      disabled={!canRead}
                      onClick={() => onOpenPdf(paper)}
                    />
                    <IconButton icon={iconFor('paperclip')} size="sm"
                      label={t('pages.paper.attachments')} onClick={() => setFilesFor(paper.id)} />
                    <IconButton
                      icon={iconFor('folderOpen')}
                      label={t('pages.literature.file_paper')}
                      size="sm"
                      disabled={archived}
                      onClick={() => onFile(paper.id)}
                    />
                    <IconButton
                      icon={iconFor('trash')}
                      disabled={archived}
                      label={t('pages.literature.btn_unlink')}
                      size="sm"
                      onClick={() => onUnlink(paper)}
                    />
                  </div>
                </td>
              </tr>
            )
          })}
        </tbody>
      </table>
      {filesFor && <Modal open title={t('pages.paper.attachments')} onClose={() => setFilesFor('')}>
        <Attachments projectId={projectId} paperId={filesFor} archived={archived} />
      </Modal>}
    </div>
  )
}
