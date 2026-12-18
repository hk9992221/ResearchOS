import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import type { LectureNoteInfo } from '@researchos/shared'
import { SelectField, TextInput } from '../../design/components'
import { useT } from '../../i18n'
import { literatureApi } from '../literature/api'

export function LectureFields({ projectId, value, onChange }: {
  projectId: string
  value: LectureNoteInfo
  onChange: (root: LectureNoteInfo) => void
}) {
  const t = useT()
  const [search, setSearch] = useState('')
  const papers = useQuery({
    queryKey: ['literature', projectId, 'lectureHandouts', search],
    queryFn: () => literatureApi.papers({ projectId, q: search || undefined, limit: 100 })
  })
  return <>
    <TextInput label={t('lecture.course')} value={value.course} onChange={course => onChange({ ...value, course })} />
    <TextInput label={t('lecture.session')} value={value.session} onChange={session => onChange({ ...value, session })} />
    <TextInput type="date" label={t('lecture.date')} value={value.date} onChange={date => onChange({ ...value, date })} />
    <TextInput label={t('lecture.topic')} value={value.topic} onChange={topic => onChange({ ...value, topic })} />
    <TextInput type="search" label={t('lecture.find_handout')} value={search} onChange={setSearch} />
    <SelectField label={t('lecture.handout')} value={value.handoutPaperId ?? ''} options={[
      { value: '', label: t('lecture.none') },
      ...(papers.data?.items.map(paper => ({ value: paper.id, label: String(paper.metadata.title ?? paper.id) })) ?? []),
      ...(value.handoutPaperId && !papers.data?.items.some(paper => paper.id === value.handoutPaperId)
        ? [{ value: value.handoutPaperId, label: value.handoutPaperId }] : [])
    ]} onChange={handoutPaperId => onChange({ ...value, handoutPaperId: handoutPaperId || undefined })} />
  </>
}
