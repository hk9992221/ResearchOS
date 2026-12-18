import type { LectureNoteInfo, Note } from '@researchos/shared'
import type { Translations } from '../../i18n'

export type NoteTemplate = 'blank' | 'lecture' | 'meeting' | 'reading' | 'experiment'

export function localDate(now = new Date()): string {
  return String(now.getFullYear()) + '-' + String(now.getMonth() + 1).padStart(2, '0') + '-' + String(now.getDate()).padStart(2, '0')
}

export function initialLecture(): LectureNoteInfo {
  return { course: '', session: '', date: localDate(), topic: '', reviewed: false }
}

export function lectureInfo(note: Note | null): LectureNoteInfo | null {
  const value = note?.metaJson?.lecture
  if (!value || Array.isArray(value) || typeof value !== 'object') return null
  const fields = value as Record<string, unknown>
  if (typeof fields.course !== 'string' || typeof fields.session !== 'string' || typeof fields.date !== 'string' ||
      typeof fields.topic !== 'string' || typeof fields.reviewed !== 'boolean') return null
  return {
    course: fields.course, session: fields.session, date: fields.date, topic: fields.topic, reviewed: fields.reviewed,
    ...(typeof fields.handoutPaperId === 'string' ? { handoutPaperId: fields.handoutPaperId } : {})
  }
}

const sections: Record<Exclude<NoteTemplate, 'blank'>, string[]> = {
  lecture: ['concepts', 'derivations', 'examples', 'questions', 'recap'],
  meeting: ['agenda', 'discussion', 'decisions', 'questions'],
  reading: ['concepts', 'evidence', 'questions', 'recap'],
  experiment: ['purpose', 'method', 'results', 'questions', 'recap']
}

export function noteTemplate(template: NoteTemplate, t: Translations, lecture?: LectureNoteInfo): string | undefined {
  if (template === 'blank') return undefined
  const lines: string[] = []
  if (template === 'lecture' && lecture) {
    lines.push('- ' + t('lecture.course') + ': ' + lecture.course, '- ' + t('lecture.session') + ': ' + lecture.session,
      '- ' + t('lecture.date') + ': ' + lecture.date, '- ' + t('lecture.topic') + ': ' + lecture.topic)
    if (lecture.handoutPaperId) lines.push('- [' + t('lecture.handout') + '](ros://paper/' + lecture.handoutPaperId + '#page=1)')
    lines.push('')
  }
  for (const section of sections[template]) lines.push('## ' + t('lecture.section_' + section), '', '')
  return lines.join('\n')
}
