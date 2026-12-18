import { useEffect, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import type { DbField, LectureNoteInfo, Note } from '@researchos/shared'
import { Banner, Button, Modal, SelectField, TextInput } from '../../design/components'
import { useT } from '../../i18n'
import { readStorage, writeStorage } from '../../lib/storage'
import { notesApi } from './notes-api'
import styles from './notes.module.css'

const roles = ['course', 'session', 'date', 'reviewed'] as const
type Role = typeof roles[number]
type Mapping = Record<Role, string>
const empty: Mapping = { course: '', session: '', date: '', reviewed: '' }
const roleTypes: Record<Role, DbField['type']> = { course: 'text', session: 'text', date: 'date', reviewed: 'checkbox' }

export function lectureValues(info: LectureNoteInfo, mapping: Mapping): Record<string, unknown> {
  const values: Record<string, unknown> = {}
  for (const role of roles) if (mapping[role]) values[mapping[role]] = info[role]
  return values
}

export function CourseDatabaseDialog({ projectId, root, note, info, onClose, flush }: {
  projectId: string
  root: string | null
  note: Note
  info: LectureNoteInfo
  onClose: () => void
  flush: () => Promise<boolean>
}) {
  const t = useT()
  const client = useQueryClient()
  const [database, setDatabase] = useState('')
  const [mapping, setMapping] = useState<Mapping>(empty)
  const [newName, setNewName] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [created, setCreated] = useState('')
  const key = ['notes', projectId, 'linkedRecord', note.id]
  const linked = useQuery({ queryKey: key, queryFn: () => notesApi.linkedRecord(projectId, note.id) })
  const databases = useQuery({ queryKey: ['notes', projectId, 'databases'], queryFn: () => notesApi.databases(projectId) })
  const target = linked.data?.databaseId ?? database
  const fields = useQuery({ queryKey: ['notes', projectId, 'database', target, 'fields'],
    queryFn: () => notesApi.fields(projectId, target), enabled: !!target && target !== 'new' })
  const storageKey = 'researchos.lecture.mapping:' + JSON.stringify([root, projectId, target])
  useEffect(() => {
    if (!fields.data || !target) return
    let saved: Partial<Mapping> = {}
    try { saved = JSON.parse(readStorage(storageKey) ?? '{}') as Partial<Mapping> } catch { /* unavailable */ }
    const available = fields.data
    const entries = roles.map(role => {
      const choices = available.filter(field => field.type === roleTypes[role] && field.role !== 'title')
      const selected = choices.find(field => field.id === saved[role]) ?? choices.find(field => field.name === t('lecture.' + role))
      return [role, selected?.id ?? ''] as const
    })
    setMapping(Object.fromEntries(entries) as Mapping)
  }, [fields.data, target, storageKey, t])
  const complete = roles.every(role => mapping[role]) && new Set(Object.values(mapping)).size === roles.length
  const createDatabase = async (): Promise<void> => {
    if (!newName.trim()) return
    setBusy(true)
    setError('')
    try {
      const result = await notesApi.createDatabase(projectId, {
        name: newName.trim(),
        fields: [
          { name: t('pages.notes.field_title'), type: 'text', role: 'title' },
          ...roles.map(role => ({ name: t('lecture.' + role), type: roleTypes[role] }))
        ]
      })
      setDatabase(result.id)
      setCreated(result.id)
      await databases.refetch()
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
      await databases.refetch()
    } finally {
      setBusy(false)
    }
  }
  const associate = async () => {
    if (!complete || !target || busy) return
    setBusy(true)
    setError('')
    try {
      if (!await flush()) throw new Error(t('lecture.save_first'))
      // A previous promote may have committed before a connection failure.
      const existing = await notesApi.linkedRecord(projectId, note.id)
      const record = existing ?? await notesApi.promote(projectId, note.id, target)
      if (record.databaseId !== target) throw new Error(t('lecture.already_linked'))
      await notesApi.updateRecord(projectId, target, record.id, { values: lectureValues(info, mapping) }, record.updatedAt)
      writeStorage(storageKey, JSON.stringify(mapping))
      await client.invalidateQueries({ queryKey: ['notes', projectId] })
      onClose()
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
      await linked.refetch()
    } finally {
      setBusy(false)
    }
  }
  return <Modal open title={t('lecture.course_database')} onClose={busy ? () => undefined : onClose} footer={<>
    <Button disabled={busy} onClick={onClose}>{t('common.cancel')}</Button>
    {database === 'new' && !linked.data ? <Button variant="primary" disabled={busy || !newName.trim()} onClick={() => void createDatabase()}>
      {t('lecture.create_database')}
    </Button> : <Button variant="primary" disabled={busy || !complete || linked.isPending} onClick={() => void associate()}>
      {t(linked.data ? 'lecture.update_record' : 'lecture.attach_record')}
    </Button>}
  </>}>
    <div className={styles.dialogStack}>
      <p>{note.title}</p>
      {linked.data && <Banner tone="info">{t('lecture.already_linked')} {linked.data.title}</Banner>}
      <SelectField label={t('lecture.course_database')} value={target} disabled={!!linked.data || busy}
        options={[{ value: '', label: t('lecture.none') }, { value: 'new', label: t('lecture.create_database') },
          ...(databases.data ?? []).map(item => ({ value: item.id, label: item.name }))]}
        onChange={value => { setDatabase(value); setMapping(empty) }} />
      {database === 'new' && !linked.data && <>
        <TextInput label={t('lecture.database_name')} value={newName} onChange={setNewName} />
        <ul>{roles.map(role => <li key={role}>{t('lecture.' + role)}</li>)}</ul>
      </>}
      {!!target && target !== 'new' && roles.map(role => <SelectField key={role} label={t('lecture.' + role)}
        value={mapping[role]} options={[{ value: '', label: t('lecture.none') },
          ...(fields.data ?? []).filter(field => field.type === roleTypes[role] && field.role !== 'title')
            .map(field => ({ value: field.id, label: field.name }))]}
        disabled={busy} onChange={id => setMapping(current => ({ ...current, [role]: id }))} />)}
      {created && <Banner tone="success">{t('lecture.database_created')}</Banner>}
      {(error || linked.error || databases.error || fields.error) && <Banner tone="danger">
        {error || linked.error?.message || databases.error?.message || fields.error?.message}
        <Button size="sm" onClick={() => { void linked.refetch(); void databases.refetch(); if (target && target !== 'new') void fields.refetch() }}>
          {t('pages.literature.btn_retry')}
        </Button>
      </Banner>}
    </div>
  </Modal>
}
