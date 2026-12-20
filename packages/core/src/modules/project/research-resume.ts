import { z } from 'zod'
import type {
  ResearchChange, ResearchMaterial, ResearchPosition, ResearchResume, ResearchSession, ResourcePaperRef
} from '@researchos/shared'

import { formatTimestamp, isTimestamp, type Clock } from '../../clock'
import type { Db } from '../../db/open'
import { SettingsStore } from '../../settings'
import { decodeFileManifest } from '../experiments/store'

const HISTORY_KEY = 'research.sessions'
const HISTORY_SIZE = 10
const timestamp = z.string().refine(isTimestamp)
export const reminderText = z.string().max(500)
export const positionList = z.array(z.strictObject({
  kind: z.enum(['note', 'pdf', 'experiment', 'run', 'idea', 'task']),
  entityId: z.string().min(1).max(64),
  at: timestamp,
  page: z.number().int().positive().optional(),
  reading:z.strictObject({
    revision:z.string().min(1).max(128).optional(),document:z.string().min(1).max(128).optional(),
    translation:z.string().min(1).max(128).optional(),block:z.string().min(1).max(128).optional(),
    mode:z.enum(['original','zh','parallel']).optional()
  }).optional(),
  cursor: z.number().int().nonnegative().optional(),
  view: z.string().regex(/^[a-z_]{1,32}$/).optional()
})).max(12)

const sessionSchema = z.object({
  endedAt: timestamp,
  reminder: reminderText,
  positions: positionList,
  progress: z.array(z.object({
    actor: z.enum(['user', 'mcp', 'ai']), summary: z.string().max(500), at: timestamp
  })).max(8)
})

function history(store: SettingsStore): ResearchSession[] {
  const raw = store.get(HISTORY_KEY)
  if (!raw) return []
  try {
    const list: unknown = JSON.parse(raw)
    if (!Array.isArray(list)) return []
    return list.slice(0, HISTORY_SIZE).flatMap((item) => {
      const result = sessionSchema.safeParse(item)
      return result.success ? [result.data] : []
    })
  } catch {
    return []
  }
}

// A merged note.updated keeps its first save in created_at. The last save and
// the last actor live in its payload, and can fall on the next local day.
function changes(db: Db, now: Date, todayOnly: boolean): ResearchChange[] {
  const until = formatTimestamp(now)
  const filter = "NOT (entity_type = 'project' AND event_type = 'entity.created')"
  const latest = todayOnly ? undefined : db.prepare(
    `SELECT created_at FROM activities WHERE created_at <= ? AND ${filter} ORDER BY created_at DESC LIMIT 1`
  ).get(until) as { created_at: string } | undefined
  const date = latest ? new Date(latest.created_at) : now
  const midnight = new Date(date.getFullYear(), date.getMonth(), date.getDate())
  // Merges share one UTC date, so include the UTC day containing midnight.
  const from = formatTimestamp(midnight).slice(0, 10) + 'T00:00:00.000Z'
  const rows = db.prepare(`
    SELECT CASE WHEN event_type = 'note.updated' THEN coalesce(json_extract(payload,'$.last_saved_at'),created_at)
                ELSE created_at END AS at,
           coalesce(json_extract(payload,'$.actor'), actor) AS actor,
           substr(json_extract(payload,'$.summary'),1,500) AS summary
      FROM activities
     WHERE created_at BETWEEN ? AND ? AND ${filter} AND json_valid(payload)
     ORDER BY at DESC, id DESC LIMIT 64
  `).all(from, until) as ResearchChange[]
  const result: ResearchChange[] = []
  for (const row of rows) {
    if (typeof row.at !== 'string' || !isTimestamp(row.at) || row.at > until || typeof row.summary !== 'string') continue
    if (!todayOnly && !result.length) {
      const last = new Date(row.at)
      midnight.setFullYear(last.getFullYear(), last.getMonth(), last.getDate())
    }
    if (Date.parse(row.at) < midnight.getTime()) break
    const summary = row.summary.trim().slice(0, 500)
    if (!summary || result.some((entry) => entry.actor === row.actor && entry.summary === summary)) continue
    if (row.actor === 'user' || row.actor === 'mcp' || row.actor === 'ai') result.push({ ...row, summary })
    if (result.length === 8) break
  }
  return result
}

export function saveResearchSession(
  db: Db, clock: Clock, reminder: string, positions: ResearchPosition[]
): ResearchSession {
  const now = clock.now()
  const store = new SettingsStore(db, 'project', clock)
  const session: ResearchSession = sessionSchema.parse({
    endedAt: formatTimestamp(now), reminder: reminder.trim(), progress: changes(db, now, true), positions
  })
  store.setJson(HISTORY_KEY, [session, ...history(store).slice(0, HISTORY_SIZE - 1)])
  return session
}

const OPEN_TASKS = `FROM tasks t LEFT JOIN task_columns c ON c.name = t."column"
  WHERE t.deleted_at IS NULL AND t.completed_at IS NULL AND t.archived_at IS NULL AND coalesce(c.is_done,0) = 0`

// Look up titles and parent IDs in this project. Cached URLs and titles never
// decide where a restored document goes.
const sources = {
  note: "SELECT id AS entityId, title, updated_at AS at FROM notes WHERE deleted_at IS NULL AND file_state = 'ok'",
  idea: "SELECT id AS entityId, title, updated_at AS at FROM ideas WHERE deleted_at IS NULL AND status IN ('New','Researching','Validating')",
  experiment: 'SELECT id AS entityId, title, updated_at AS at FROM experiments WHERE deleted_at IS NULL',
  run: `SELECT r.id AS entityId, e.title || CASE WHEN r.title = '' THEN '' ELSE ' · ' || r.title END AS title,
               r.updated_at AS at, e.id AS experimentId
          FROM runs r JOIN experiments e ON e.id = r.experiment_id
         WHERE r.deleted_at IS NULL AND e.deleted_at IS NULL`,
  task: `SELECT t.id AS entityId, t.title, t.updated_at AS at ${OPEN_TASKS}`
}

// Use the existing manifests, without walking external directories on project open.
function recentFiles(db: Db): ResearchMaterial[] {
  const snapshots = db.prepare(`
    SELECT s.id, s.target_type AS kind, s.target_id AS entityId, s.file_manifest AS manifest,
           e.title, e.id AS experimentId
      FROM snapshots s
      LEFT JOIN runs r ON s.target_type = 'run' AND r.id = s.target_id AND r.deleted_at IS NULL
      JOIN experiments e ON e.id = CASE WHEN s.target_type = 'run' THEN r.experiment_id ELSE s.target_id END
     WHERE e.deleted_at IS NULL
     ORDER BY s.created_at DESC, s.id DESC LIMIT 3
  `).all() as Array<{
    id: string; kind: 'experiment' | 'run'; entityId: string; manifest: string; title: string; experimentId: string
  }>
  const files: ResearchMaterial[] = []
  const seen = new Set<string>()
  for (const { manifest, id, ...target } of snapshots) {
    for (const file of decodeFileManifest(manifest)) {
      const key = JSON.stringify([target.entityId, file.path])
      if (!file.path || file.exclusionReason || !isTimestamp(file.mtime) || seen.has(key)) continue
      seen.add(key)
      files.push({ ...target, at: file.mtime, view: 'snapshots', snapshotId: id, source: file.path })
    }
  }
  return files.sort((a, b) => b.at.localeCompare(a.at)).slice(0, 3)
}

function liveMaterials(
  db: Db, projectId: string, positions: ResearchPosition[], paperRef: (id: string,reading?:ResearchPosition['reading']) => ResourcePaperRef
): ResearchMaterial[] {
  const materials: ResearchMaterial[] = []
  const add = (item: ResearchMaterial): void => {
    if (!materials.some((other) => other.kind === item.kind && other.entityId === item.entityId)) materials.push(item)
  }
  const linked = db.prepare('SELECT 1 FROM project_papers WHERE project_id = ? AND paper_id = ?')
  for (const position of positions.sort((a, b) => b.at.localeCompare(a.at))) {
    const { kind, entityId } = position
    if (kind === 'pdf') {
      if (!linked.get(projectId, entityId)) continue
      const paper = paperRef(entityId,position.reading)
      if (!paper.missing) add({ ...position, title: paper.title })
    } else {
      const item = db.prepare(`SELECT * FROM (${sources[kind]}) WHERE entityId = ?`).get(entityId) as ResearchMaterial | undefined
      if (item) add({ ...item, ...position })
    }
  }
  const recent: ResearchMaterial[] = []
  for (const kind of ['note', 'run', 'experiment', 'idea'] as const) {
    const rows = db.prepare(`${sources[kind]} ORDER BY at DESC, entityId LIMIT ?`).all(kind === 'note' ? 3 : 1) as ResearchMaterial[]
    for (const row of rows) recent.push({ ...row, kind })
  }
  for (const row of recent.sort((a, b) => b.at.localeCompare(a.at))) add(row)
  return [...materials, ...recentFiles(db)]
}

export function readResearchResume(
  db: Db, clock: Clock, positions: ResearchPosition[], paperRef: (id: string,reading?:ResearchPosition['reading']) => ResourcePaperRef, projectId: string
): ResearchResume {
  const now = clock.now()
  const sessions = history(new SettingsStore(db, 'project', clock))
  const saved = sessions[0]
  const materials = liveMaterials(db, projectId, [...positions, ...(saved?.positions ?? [])], paperRef)
  const tasks: ResearchResume['tasks'] = []
  for (const blocked of [false, true]) {
    const rows = db.prepare(`
      SELECT t.id, t.title, t.updated_at AS updatedAt ${OPEN_TASKS} AND t.blocked = ?
       ORDER BY CASE c.kind WHEN 'in_progress' THEN 0 WHEN 'review' THEN 1 ELSE 2 END,
                coalesce(nullif(t.deadline,''),'9999-12-31'),
                CASE t.priority WHEN 'high' THEN 0 WHEN 'medium' THEN 1 ELSE 2 END, t.updated_at DESC, t.id
       LIMIT 3
    `).all(Number(blocked)) as Array<Omit<ResearchResume['tasks'][number], 'blocked'>>
    for (const row of rows) tasks.push({ ...row, blocked })
  }
  const rejected = db.prepare(`
    SELECT id, title, rejection_reason AS reason, updated_at AS updatedAt
      FROM ideas WHERE deleted_at IS NULL AND status = 'Rejected'
     ORDER BY updated_at DESC, id LIMIT 2
  `).all() as ResearchResume['rejected']
  const recent = changes(db, now, false)
  const progress = saved && (!recent[0] || recent[0].at <= saved.endedAt) ? saved.progress : recent
  const until = formatTimestamp(now)
  const lastAt = [saved?.endedAt, progress[0]?.at, ...materials.filter((item) => !item.source).map((item) => item.at),
    ...tasks.map((task) => task.updatedAt), rejected[0]?.updatedAt]
    .filter((time): time is string => !!time && isTimestamp(time) && time <= until).sort().at(-1) ?? null
  return { lastAt, sessions, progress, materials, tasks, rejected }
}
