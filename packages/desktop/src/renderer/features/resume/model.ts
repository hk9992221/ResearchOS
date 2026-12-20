import type { ResearchChange, ResearchMaterial, ResearchResume } from '@researchos/shared'
import type { Translations } from '../../i18n'
import { routeHref } from '../../routes'
import { relativeTime } from '../home/format'
import { truncateRunes } from '../overview/format'

interface Row {
  text: string
  href?: string
}

export function elapsed(t: Translations, lastAt: string): string {
  const now = Date.now()
  const hours = Math.floor((now - Date.parse(lastAt)) / 3600000)
  if (hours >= 24) return t('resume.elapsed', { days: Math.floor(hours / 24), hours: hours % 24 })
  const time = relativeTime(lastAt, now)
  return t('resume.recent', { time: t(time.key, time.vars) })
}

export function changeText(change: ResearchChange): string {
  return change.actor === 'user' ? change.summary : change.actor.toUpperCase() + ' · ' + change.summary
}

import { readingParams } from '../../lib/work-resume'

function materialRow(t: Translations, projectId: string, item: ResearchMaterial): Row {
  const { kind, entityId, page, cursor, view, experimentId } = item
  const path = routeHref(kind, { projectId, entityId })
  const params = kind === 'pdf' ? readingParams(item.reading,page) : new URLSearchParams()
  const label = kind === 'pdf' ? (item.reading?.mode ? t(item.reading.mode === 'zh' ? 'pages.pdf.chinese' : item.reading.mode === 'parallel' ? 'pages.pdf.parallel' : 'pages.pdf.original') : 'PDF') : t('shell.page.' + kind)
  const parts = [label, item.title || t('shell.overview.untitled')]
  if (kind === 'pdf' && page) {
    parts.push(t('shell.home.pdf_page', { page }))
    params.set('page', String(page))
  }
  if (kind === 'note' && cursor !== undefined) params.set('cursor', String(cursor))
  if (kind === 'run' && experimentId) params.set('experiment', experimentId)
  if (view && (kind === 'run' || kind === 'experiment' || kind === 'idea')) params.set('view', view)
  if (item.snapshotId && item.source) {
    params.set('snapshot', item.snapshotId)
    params.set('source', item.source)
    parts.splice(0, 2, t('resume.file'), item.source, item.title)
  }
  return { text: parts.join(' · '), href: path && path + (params.size ? '?' + params.toString() : '') }
}

export function resumeModel(
  t: Translations, data: ResearchResume, projectId: string, name: string, focus: string
) {
  const materials = data.materials.map((item) => materialRow(t, projectId, item))
  const tasks = data.tasks.map((task) => ({
    text: task.title, href: routeHref('task', { projectId, entityId: task.id }), blocked: task.blocked
  }))
  for (const task of tasks) {
    if (!materials.some((item) => item.href === task.href)) materials.push({ ...task, text: t('shell.page.task') + ' · ' + task.text })
  }
  const history = data.sessions.map((session) => {
    const point = session.positions[0]
    const live = point && data.materials.find((row) =>
      !row.source && row.kind === point.kind && row.entityId === point.entityId)
    const target = live && point && materialRow(t, projectId, {
      ...point, title: live.title, experimentId: live.experimentId
    })
    return { ...session, target }
  })
  const current = materials[0]
  const reminder = data.sessions[0]?.reminder
  const progress: Row[] = data.progress.map((change) => ({ text: changeText(change) }))
  const paused: Row[] = tasks.filter((task) => task.blocked)
  if (reminder) paused.unshift({ text: reminder })
  if (current && !paused.length && data.materials.length) paused.push(current)
  const rejected = data.rejected.map((idea) => ({
    text: [idea.title, idea.reason].filter(Boolean).join(' · '),
    href: routeHref('idea', { projectId, entityId: idea.id })
  }))
  const next: Row[] = tasks.filter((task) => !task.blocked)
  if (!next.length && focus.trim()) next.push({ text: truncateRunes(focus.trim(), 180) })
  if (!next.length && current && !paused.includes(current) && data.materials.length) {
    next.push({ ...current, text: t('resume.continueAt', { name: current.text }) })
  }
  const sections = [
    { title: t('resume.progress'), rows: progress },
    { title: t('resume.paused'), rows: paused },
    { title: t('resume.rejected'), rows: rejected },
    { title: t('resume.next'), rows: next }
  ].filter((item) => item.rows.length)
  const brief = [
    t('resume.instructions'), name,
    focus.trim() && t('resume.focus') + '\n' + truncateRunes(focus.trim(), 800),
    ...sections.map(({ title, rows }) => [title, ...rows.map(({ text }) => '• ' + text)].join('\n')),
    materials.length && [t('resume.related'), ...materials.map(({ text }) => '• ' + text)].join('\n')
  ].filter(Boolean).join('\n\n')
  return { current, materials, sections, brief, history }
}
