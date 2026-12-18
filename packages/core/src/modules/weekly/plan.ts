import { AppError, AppErrorCode, type WeeklyPlanInput, type WeeklyPlanSnapshot, type WeeklyPlanReviewItem } from '@researchos/shared'
import { isoWeek } from './period'
import type { WeeklyContext } from './context'
import type { ActivityDigest, WeeklyReport } from './types'

function conflict(taskId?: string): never {
  throw new AppError(AppErrorCode.Conflict, 'Plan changed. Refresh before confirming.', {taskId, reason:'weekly.plan_conflict'})
}

export function readApplication(context: WeeklyContext, reportId: string, plan: WeeklyPlanInput): WeeklyPlanSnapshot | undefined {
  const row = context.handle.db.prepare('SELECT request,result FROM weekly_plan_applications WHERE report_id = ? AND version = ?').get(reportId,plan.expectedUpdatedAt) as {request:string;result:string}|undefined
  if (!row) return undefined
  if (row.request !== JSON.stringify(plan)) conflict()
  return JSON.parse(row.result)
}

export function reviewPlan(context: WeeklyContext, report: WeeklyReport): WeeklyPlanReviewItem[] {
  const week = isoWeek(report.period.startDate)
  const previous = context.handle.db.prepare("SELECT meta FROM weekly_reports WHERE status='confirmed' AND deleted_at IS NULL AND period_end < ? ORDER BY period_end DESC, confirmed_at DESC").all(report.period.startDate) as Array<{meta:string}>
  const snapshot = previous.map(row => (JSON.parse(row.meta) as {plan?:WeeklyPlanSnapshot}).plan).find(plan => plan?.targetWeek === week)
  if (!snapshot) return []
  return snapshot.items.map(item => {
    const task = context.handle.db.prepare('SELECT t.week_plan,t.deleted_at,t.archived_at,t.completed_at,t.blocked,coalesce(c.is_done,0) done FROM tasks t LEFT JOIN task_columns c ON c.name=t."column" WHERE t.id=?').get(item.taskId) as {week_plan:string|null;deleted_at:string|null;archived_at:string|null;completed_at:string|null;blocked:number;done:number}|undefined
    let state: WeeklyPlanReviewItem['state'] = 'planned'
    if (!task || task.deleted_at || task.archived_at) state = 'removed'
    else if (task.completed_at || task.done) state = 'completed'
    else if (task.week_plan && task.week_plan > week) state = 'carried'
    else if (task.blocked) state = 'blocked'
    else if (task.week_plan === null && item.origin !== 'deadline') state = 'removed'
    return {taskId:item.taskId,title:item.title,originalWeek:item.originalWeek,targetWeek:week,state}
  })
}

export function applyPlan(context: WeeklyContext, report: WeeklyReport, digest: ActivityDigest, input: WeeklyPlanInput): WeeklyPlanSnapshot {
  const existing = readApplication(context, report.id, input)
  if (existing) return existing
  const targetWeek = isoWeek(report.period.endExclusiveDate)
  if (report.updatedAt !== input.expectedUpdatedAt || report.contentHash !== input.expectedHash || targetWeek !== input.targetWeek) conflict()
  if (!context.kanban && (input.carryOver.length || input.newTasks?.length)) throw new AppError(AppErrorCode.Internal, 'Kanban plan service unavailable')
  const requested = new Map(input.carryOver.map(item => [item.taskId,item.expectedUpdatedAt]))
  if (requested.size !== input.carryOver.length) conflict()
  const candidates = new Map(digest.planned.map(task => [task.ref.id,task]))
  for (const [id,version] of requested) {
    const candidate = candidates.get(id)
    if (!candidate || candidate.origin !== 'carry_over' || candidate.updatedAt !== version) conflict(id)
    const task = context.handle.db.prepare('SELECT t.updated_at,t.deleted_at,t.archived_at,t.completed_at,t.week_plan,coalesce(c.is_done,0) done FROM tasks t LEFT JOIN task_columns c ON c.name=t."column" WHERE t.id=?').get(id) as {updated_at:string;deleted_at:string|null;archived_at:string|null;completed_at:string|null;week_plan:string|null;done:number}|undefined
    if (!task || task.updated_at !== version || task.deleted_at || task.archived_at || task.completed_at || task.done || task.week_plan !== candidate.weekPlan) conflict(id)
  }
  const applied: WeeklyPlanSnapshot = {targetWeek,items:[]}
  for (const task of candidates.values()) {
    const selected = requested.has(task.ref.id)
    if (selected) {
      const moved=context.kanban!.setWeekPlan(task.ref.id,targetWeek,requested.get(task.ref.id)!)
      context.events.emit({type:'status.changed',entityType:'task',entityId:task.ref.id,actor:'user',at:context.clock.now(),summary:'顺延任务 '+task.title,old:{column:moved.column,weekPlan:task.weekPlan},new:{column:moved.column,weekPlan:targetWeek}})
    }
    if (selected || task.origin !== 'carry_over') applied.items.push({taskId:task.ref.id,title:task.title,origin:task.origin,originalWeek:task.weekPlan ?? null,applied:selected})
  }
  const prior = context.handle.db.prepare('SELECT result FROM weekly_plan_applications WHERE report_id=?').all(report.id) as Array<{result:string}>
  const previousItems = prior.flatMap(row => (JSON.parse(row.result) as WeeklyPlanSnapshot).items)
  const ids = new Set<string>()
  for (const inputTask of input.newTasks ?? []) {
    if (ids.has(inputTask.clientId)) conflict()
    ids.add(inputTask.clientId)
    const previous = previousItems.find(item => item.clientId === inputTask.clientId)
    if (previous) {
      applied.items.push(previous)
      continue
    }
    const task = context.kanban!.create({projectId:context.projectId,title:inputTask.title,weekPlan:targetWeek})
    applied.items.push({taskId:task.id,title:task.title,origin:'manual',originalWeek:null,applied:true,clientId:inputTask.clientId})
  }
  applied.items = [...new Map(applied.items.map(item => [item.taskId,item])).values()]
  context.handle.db.prepare('INSERT INTO weekly_plan_applications VALUES(?,?,?,?)').run(report.id,input.expectedUpdatedAt,JSON.stringify(input),JSON.stringify(applied))
  return applied
}