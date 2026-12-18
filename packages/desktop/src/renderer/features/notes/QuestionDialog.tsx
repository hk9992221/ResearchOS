import { useState } from 'react'
import { Button, Banner, Modal, SelectField, TextInput } from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { useQueryClient } from '@tanstack/react-query'
import { queryKeys } from '../../lib/query'

export function QuestionDialog({ projectId, noteId, source, flush, onClose }: {
  projectId: string
  noteId: string
  source: { text: string; offset: number }
  flush: () => Promise<boolean>
  onClose: () => void
}) {
  const t = useT()
  const client = useQueryClient()
  const [kind, setKind] = useState<'idea' | 'task'>('idea')
  const [title, setTitle] = useState(source.text.trim().replace(/\s+/gu, ' ').slice(0, 160))
  const [created, setCreated] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const params = new URLSearchParams({ q: source.text.trim().slice(0, 240), offset: String(source.offset) })
  const href = 'ros://note/' + noteId + '#' + params.toString()
  const content = source.text.trim() + '\n\n[' + t('lecture.source_note') + '](' + href + ')'
  const create = async () => {
    setBusy(true)
    setError('')
    try {
      if (!await flush()) throw Error(t('lecture.save_first'))
      if (kind === 'idea') {
        const id = created ?? (await ipc.invoke('project.ideas.quickAdd', { projectId, title: title.trim() })).id
        setCreated(id)
        const idea = await ipc.invoke('ideas.get', { projectId, ideaId: id })
        if (!idea.description.includes(href)) {
          await ipc.invoke('ideas.update', { projectId, ideaId: id,
            patch: { description: idea.description ? idea.description + '\n\n' + content : content },
            expectedUpdatedAt: idea.updatedAt })
        }
        await ipc.invoke('ideas.links.add', { projectId, ideaId: id, target: { type: 'note', id: noteId } })
        await client.invalidateQueries({ queryKey: queryKeys.ideas.all(projectId) })
      } else {
        await ipc.invoke('kanban.tasks.create', { projectId, title: title.trim(), descriptionMd: content })
        await client.invalidateQueries({ queryKey: ['kanban', projectId] })
      }
      onClose()
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusy(false)
    }
  }
  return <Modal open title={t('lecture.convert_question')} onClose={busy ? () => undefined : onClose} footer={<>
    <Button disabled={busy} onClick={onClose}>{t('common.cancel')}</Button>
    <Button variant="primary" disabled={busy || !title.trim()} onClick={() => void create()}>{t(created ? 'pages.literature.btn_retry' : 'pages.notes.dialog_create')}</Button>
  </>}>
    <SelectField label={t('lecture.convert_question')} value={kind} disabled={!!created || busy} options={[
      { value: 'idea', label: t('lecture.to_idea') }, { value: 'task', label: t('lecture.to_task') }
    ]} onChange={value => setKind(value as 'idea' | 'task')} />
    <TextInput label={t('pages.notes.field_title')} value={title} onChange={setTitle} readOnly={!!created || busy} />
    <blockquote>{source.text}</blockquote>
    <p>{href}</p>
    {error && <Banner tone="danger">{error}</Banner>}
  </Modal>
}
