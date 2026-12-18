import type { Observation, StatisticGroup, StatisticsReport, StatisticsRequest } from '@researchos/shared'
import type { Db } from '../../db/open'
import { canonical, metricIdentity } from './comparability'
import { decodeGitInfo, decodeMetricSet, decodeRunParams, loadExperiment } from './store'
import { invalidInput } from './errors'

const seedKeys = ['seed', 'random_seed', 'random_state']

export function summarize(values: readonly number[]) {
  let n = 0, mean = 0, sum = 0, min = Infinity, max = -Infinity
  for (const value of values) {
    if (!Number.isFinite(value)) continue
    n++
    const diff = value - mean
    mean += diff / n
    sum += diff * (value - mean)
    min = Math.min(min, value)
    max = Math.max(max, value)
  }
  if (!n) return null
  return { n, mean, min, max, sd: n > 1 ? Math.sqrt(Math.max(0, sum / (n - 1))) : null }
}

export function groupObservations(runs: Observation[], input: StatisticsRequest): StatisticsReport {
  const excluded: StatisticsReport['excluded'] = []
  const groups = new Map<string, Pick<StatisticGroup, 'observations' | 'params'> & { seeds: Set<string> }>()
  const selected = input.selected && new Set(input.selected)
  const measure = input.measure ?? runs.flatMap(r => r.metrics)[0]?.key
  for (const run of runs) {
    const reject = (reason: string) => excluded.push({ runId: run.id, reason })
    if (selected && !selected.has(run.id)) { reject('unselected'); continue }
    if (input.runVersions?.[run.id] && input.runVersions[run.id] !== run.version) { reject('changed'); continue }
    if (run.status !== 'finished') { reject('unfinished'); continue }
    const version = run.versions.find(v => v.id === run.snapshotId)
    if (!version) { reject('missingSnapshot'); continue }
    if (version.status === 'pending') { reject('pending'); continue }
    const choice = input.metricIndices?.[run.id]
    const indices = run.metrics.flatMap((m, i) => m.key === measure && (choice === undefined || choice === i) ? [i] : [])
    if (indices.length > 1) { reject('ambiguous'); continue }
    const index = indices[0] ?? -1
    const item = run.metrics[index]
    const value = item?.metric.value
    if (!item || typeof value !== 'number' || !Number.isFinite(value)) { reject('missing'); continue }
    if (!item.known && !input.reviewed) { reject('unknown'); continue }
    const seed = seedKeys.map(key => run.params[key]?.trim()).find(Boolean)
    if (!seed && !input.repeatNote?.trim()) { reject('noSeed'); continue }
    const params = Object.fromEntries(Object.entries(run.params).filter(([key]) => !seedKeys.includes(key)))
    const id = canonical(params)
    const group = groups.get(id) ?? { observations: [], params, seeds: new Set<string>() }
    if (seed && group.seeds.has(seed)) { reject('duplicateSeed'); continue }
    if (seed) group.seeds.add(seed)
    group.observations.push({ runId: run.id, index, value })
    groups.set(id, group)
  }
  for (const id of selected ?? []) {
    if (!runs.some(run => run.id === id)) excluded.push({runId:id, reason:'missing'})
  }
  return { runs, excluded, groups: [...groups].map(([id, { observations, params }]) => ({
    id, params, observations, ...summarize(observations.map(o => o.value))!
  })) }
}

type Row = {
  id: string; title: string; status: Observation['status']; version: string; params: string
  snapshotId: string | null; at: string; approval: Observation['versions'][number]['status']
}

export function statistics(db: Db, input: StatisticsRequest): StatisticsReport {
  const list = db.prepare(`
    SELECT r.id, r.title, r.status, r.updated_at AS version, r.params,
           s.id AS snapshotId, s.created_at AS at,
           CASE WHEN coalesce(s.ai_output_id,'')='' THEN 'manual'
                WHEN o.status='confirmed' THEN 'confirmed' ELSE 'pending' END AS approval
    FROM runs r LEFT JOIN snapshots s ON s.target_type='run' AND s.target_id=r.id
      AND (s.ai_analysis IS NULL OR CASE WHEN json_valid(s.ai_analysis)
           THEN coalesce(json_extract(s.ai_analysis,'$.kind'),'results')='results' ELSE 0 END)
    LEFT JOIN ai_outputs o ON o.id=s.ai_output_id
    WHERE r.experiment_id=? AND r.deleted_at IS NULL
    ORDER BY r.created_at, r.id, s.created_at DESC, s.id DESC`)
  const byId = new Map<string, Observation>()
  for (const experimentId of new Set(input.experimentIds)) {
    loadExperiment(db, experimentId, false)
    for (const row of list.all(experimentId) as Row[]) {
      if (!byId.has(row.id)) byId.set(row.id, {
        id: row.id, experimentId, title: row.title || row.id.slice(0, 8), status: row.status,
        version: row.version, params: Object.fromEntries(Object.entries(decodeRunParams(row.params)).map(([k,v]) => [k, v.value])),
        versions: [], snapshotId: null, git: null, metrics: []
      })
      if (row.snapshotId) byId.get(row.id)!.versions.push({ id: row.snapshotId, at: row.at, status: row.approval })
    }
  }
  const snapshot = db.prepare('SELECT metrics, git_info FROM snapshots WHERE id=? AND target_id=? AND target_type=\'run\'')
  for (const run of byId.values()) {
    const pinned = input.versions[run.id]
    run.snapshotId = pinned ?? (run.versions.find(v => v.status !== 'pending') ?? run.versions[0])?.id ?? null
    if (!run.snapshotId) continue
    if (!run.versions.some(v => v.id === run.snapshotId)) throw invalidInput('Invalid snapshot selection')
    const data = snapshot.get(run.snapshotId, run.id) as { metrics: string; git_info: string }
    const git = decodeGitInfo(data.git_info)
    if (git) run.git = { commit: git.commit, dirty: git.dirty }
    const params = Object.fromEntries(Object.entries(run.params).map(([key, value]) => [key, { value }]))
    run.metrics = decodeMetricSet(data.metrics).metrics.map(metric => ({ metric, ...metricIdentity(metric, params) }))
  }
  return groupObservations([...byId.values()], input)
}
