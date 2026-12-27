import { DocumentBody } from '../html/DocumentBody'
import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Banner, Button, EmptyState, IconButton, Modal, SelectField, Skeleton } from '../../design/components'
import { iconFor } from '../../app/icons'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import type { useBodyEditor } from './useBodyEditor'
import styles from './notes.module.css'

export function NoteHistory({ editor, readOnly }: {
  editor: ReturnType<typeof useBodyEditor>
  readOnly: boolean
}): JSX.Element {
  const t = useT()
  const [open, setOpen] = useState(false)
  const [choice, setChoice] = useState<number | null>(null)
  const { projectId, noteId } = editor
  const base = ['notes', projectId, 'history', noteId]
  const request = { projectId: projectId ?? '', noteId: noteId ?? '' }
  const list = useQuery({
    queryKey: base,
    queryFn: () => ipc.invoke('notes.history.list', request),
    enabled: open && editor.ready,
    staleTime: 0
  })
  const versions = list.data ?? []
  const selected = versions.find((version) => version.id === choice) ?? versions[0]
  const version = useQuery({
    queryKey: [...base, selected?.id],
    queryFn: () => ipc.invoke('notes.history.get', { ...request, versionId: selected!.id }),
    enabled: open && editor.ready && !!selected
  })
  const error = list.error ?? version.error
  const restore = (): void => {
    if (!version.data || editor.state !== 'saved' || readOnly) return
    editor.change(version.data.markdown)
    void editor.flush()
    setOpen(false)
  }
  return (
    <>
      <IconButton
        icon={iconFor('clock')}
        label={t('pages.notes.history')}
        size="sm"
        disabled={!editor.ready}
        onClick={() => {
          setChoice(null)
          setOpen(true)
        }}
      />
      <Modal open={open} title={t('pages.notes.history')} onClose={() => setOpen(false)}
        footer={
          <>
            <Button variant="secondary" onClick={() => setOpen(false)}>{t('pages.notes.btn_cancel')}</Button>
            {!readOnly && (
              <Button variant="primary" onClick={restore}
                disabled={!version.data || editor.state !== 'saved' || editor.text === version.data.markdown}>
                {t('pages.notes.history_restore')}
              </Button>
            )}
          </>
        }
      >
        {error ? <Banner tone="danger">{error.message}</Banner> : list.isPending ? <Skeleton /> : !selected ? (
          <EmptyState compact headingLevel={3} title={t('pages.notes.history_empty')} />
        ) : (
          <>
            <SelectField label={t('pages.notes.history')} hideLabel value={String(selected.id)}
              options={versions.map((item) => ({
                value: String(item.id),
                label: new Date(item.savedAt).toLocaleString() + ' · ' + item.preview.replace(/\s+/g, ' ').slice(0, 48)
              }))}
              onChange={(id) => setChoice(Number(id))}
            />
            {version.isPending ? <Skeleton /> : <DocumentBody key={selected.id} readOnly value={version.data?.markdown ?? ''}>
              <pre className={styles.versionPreview}>{version.data?.markdown}</pre>
            </DocumentBody>}
          </>
        )}
      </Modal>
    </>
  )
}
