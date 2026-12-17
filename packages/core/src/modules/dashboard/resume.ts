import type { DashboardResume } from '@researchos/shared'

import { dayStamp } from '../../clock'
import type { Db } from '../../db/open'

// Deadlines are local calendar dates, including across DST and month boundaries.
function localDay(now: Date, offset: number): string {
  return dayStamp(Date.UTC(now.getFullYear(), now.getMonth(), now.getDate() + offset))
}

const OPEN_TASKS = `SELECT t.id, t.title, t.deadline
  FROM tasks t LEFT JOIN task_columns c ON c.name = t."column"
  WHERE t.deleted_at IS NULL AND t.archived_at IS NULL AND t.completed_at IS NULL
    AND COALESCE(c.is_done, 0) = 0 AND t.deadline <> ''`

export function readResume(db: Db, now: Date): DashboardResume {
  const notes = db.prepare(
    `SELECT id, title, updated_at AS updatedAt FROM notes
      WHERE deleted_at IS NULL AND file_state = 'ok'
      ORDER BY updated_at DESC, id LIMIT 2`
  ).all() as DashboardResume['notes']
  const ideas = db.prepare(
    `SELECT id, title, updated_at AS updatedAt FROM ideas
      WHERE deleted_at IS NULL AND status IN ('New', 'Researching', 'Validating')
      ORDER BY updated_at DESC, id LIMIT 2`
  ).all() as DashboardResume['ideas']
  // Match RunSummary.lastAnalyzedAt. A sibling's snapshot does not cover this run.
  const runs = db.prepare(
    `SELECT r.id, r.title, r.updated_at AS updatedAt, e.id AS experimentId, e.title AS experimentTitle
       FROM runs r JOIN experiments e ON e.id = r.experiment_id
      WHERE r.deleted_at IS NULL AND e.deleted_at IS NULL AND r.status = 'finished'
        AND NOT EXISTS (SELECT 1 FROM snapshots s WHERE s.target_type = 'run' AND s.target_id = r.id)
      ORDER BY r.updated_at DESC, r.id LIMIT 2`
  ).all() as DashboardResume['runs']
  // Keep one overdue slot so a backlog cannot crowd out upcoming deadlines.
  const today = localDay(now, 0)
  const tasks = db.prepare(
    `SELECT * FROM (${OPEN_TASKS} AND t.deadline < ? ORDER BY t.deadline DESC, t.id LIMIT 1)
     UNION ALL
     SELECT * FROM (${OPEN_TASKS} AND t.deadline BETWEEN ? AND ? ORDER BY t.deadline, t.id LIMIT 2)`
  ).all(today, today, localDay(now, 7)) as DashboardResume['tasks']
  return { notes, ideas, runs, tasks }
}
