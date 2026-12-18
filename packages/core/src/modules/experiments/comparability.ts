import type { Metric, RunParams } from '@researchos/shared'
import type { Db } from '../../db/open'
import { decodeMetricSet, decodeRunParams } from './store'

export function canonical(value: unknown): string {
  return JSON.stringify(value, (_, item) =>
    item !== null && typeof item === 'object' && !Array.isArray(item)
      ? Object.fromEntries(Object.keys(item).sort().map(key => [key, item[key]]))
      : item)
}

export function metricIdentity(metric: Pick<Metric, 'key' | 'unit' | 'context'>, params: RunParams) {
  const context = metric.context ?? {}
  const fields = ['dataset', 'dataset_version', 'split', 'protocol', 'task']
  const conditions = Object.fromEntries(fields.map(name => [name, params[name]?.value ?? '']))
  const dataset = context.dataset ?? conditions.dataset
  const split = context.split ?? conditions.split
  return {
    key: canonical([metric.key, metric.unit, context, conditions]),
    known: Boolean(dataset && split && metric.unit?.trim())
  }
}

export interface ComparisonCheck {
  state: 'comparable' | 'incomparable' | 'review'
  pair: [string, string] | null
  reason: 'matched' | 'too_few' | 'no_match' | 'unknown_context'
}

/** Latest eligible result per completed run. Keep older confirmed results when a new draft arrives. */
export function checkExperimentComparison(db: Db, experimentId: string): ComparisonCheck {
  const rows = db.prepare(`
    SELECT r.id, r.params, coalesce(s.metrics, '{}') AS metrics
    FROM runs r LEFT JOIN snapshots s ON s.id = (
      SELECT ss.id FROM snapshots ss LEFT JOIN ai_outputs o ON o.id = ss.ai_output_id
      WHERE ss.target_type = 'run' AND ss.target_id = r.id
        AND (coalesce(ss.ai_output_id,'') = '' OR o.status = 'confirmed')
        AND (ss.ai_analysis IS NULL OR CASE WHEN json_valid(ss.ai_analysis)
             THEN coalesce(json_extract(ss.ai_analysis, '$.kind'),'results') = 'results' ELSE 0 END)
      ORDER BY ss.created_at DESC, ss.id DESC LIMIT 1
    )
    WHERE r.experiment_id = ? AND r.status = 'finished' AND r.deleted_at IS NULL
    ORDER BY r.id`).all(experimentId) as { id: string; params: string; metrics: string }[]
  if (rows.length < 2) return { state: 'incomparable', reason: 'too_few', pair: null }
  const seen = new Map<string, string>()
  let uncertain: [string, string] | null = null
  for (const run of rows) {
    const params = decodeRunParams(run.params)
    const metrics = new Map<string, boolean | null>()
    for (const metric of decodeMetricSet(run.metrics).metrics) {
      if (!metric.key.trim() || !Number.isFinite(metric.value)) continue
      const { key, known } = metricIdentity(metric, params)
      metrics.set(key, metrics.has(key) ? null : known)
    }
    for (const [key, known] of metrics) {
      if (known === null) continue
      const other = seen.get(key)
      if (other) {
        if (known) return { state: 'comparable', reason: 'matched', pair: [other, run.id] }
        uncertain ??= [other, run.id]
      } else seen.set(key, run.id)
    }
  }
  return uncertain
    ? { state: 'review', reason: 'unknown_context', pair: uncertain }
    : { state: 'incomparable', reason: 'no_match', pair: null }
}
