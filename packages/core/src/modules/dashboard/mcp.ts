import { z } from 'zod'
import { AppErrorCode, type ResearchPosition } from '@researchos/shared'
import { appError } from '../../errors'
import { positionList, reminderText } from '../project/research-resume'
import { ok, readTool, writeTool } from '../mcp/tools'
import type { HandlerContext, ToolDefinition } from '../mcp/types'
import type { DashboardService } from './index'

const id = z.string().min(1).max(64)
const pins = z.array(id).max(1000)
const natural = z.number().int().nonnegative()
const recent = z.object({
  kind: z.enum(['note','pdf','run']), projectId: id, entityId: id, title: z.string().max(2048),
  at: z.string().datetime(), page: natural.positive().optional(), cursor: natural.optional(), experimentId: id.optional()
})
const desktopView = z.object({
  pinned: pins.catch([]), capture: id.nullable().catch(null), positions: positionList.catch([]),
  recent: z.array(recent).max(30).catch([])
})
type PreferenceUpdate = { pinned?: string[]; capture?: string | null }
export type DesktopRequest =
  | { op: 'read'; projectId?: string }
  | { op: 'update'; changes: PreferenceUpdate }
  | { op: 'open'; path: string }

/** Only these workspace-scoped operations can cross the renderer boundary. */
export type DashboardDesktop = (root: string, request: DesktopRequest) => Promise<unknown>

function dashboard(ctx: HandlerContext): DashboardService {
  const service = ctx.services.dashboard as DashboardService | undefined
  if (!service) throw appError(AppErrorCode.NotWorkspace, '工作区未打开')
  return service
}

async function desktop(ctx: HandlerContext, request: DesktopRequest) {
  const bridge = ctx.services['dashboard.desktop'] as DashboardDesktop | undefined
  if (!bridge) throw appError(AppErrorCode.CapabilityInvalid, '桌面窗口不可用')
  const ws = dashboard(ctx).project.workspace
  const result = await bridge(ws.root, request)
  if (!ws.isOpen) throw appError(AppErrorCode.NotWorkspace, '工作区已切换')
  return desktopView.parse(result)
}

async function readDesktop(ctx: HandlerContext, projectId?: string) {
  try { return await desktop(ctx, { op: 'read', projectId }) }
  catch { return null }
}

async function positionsFor(ctx: HandlerContext, projectId: string, explicit?: ResearchPosition[]) {
  if (explicit) return explicit
  const view = await readDesktop(ctx, projectId)
  if (view?.positions.length) return view.positions
  return (view?.recent ?? []).filter(item => item.projectId === projectId).slice(0,12)
    .map(({kind,entityId,at,page,cursor}) => ({kind,entityId,at,page,cursor}))
}

function invalid(message: string): never { throw appError(AppErrorCode.InvalidArgument, message) }

const openMaterial = z.strictObject({
  project_id: id, kind: z.enum(['pdf','note','idea','task','run','experiment']), entity_id: id,
  page: natural.positive().optional(), annotation: id.optional(), block: id.optional(), offset: natural.optional(),
  cursor: natural.optional(), query: z.string().max(500).optional(),
  split_paper_id: id.optional(), split_note_id: id.optional()
})

function materialRoute(ctx: HandlerContext, args: z.infer<typeof openMaterial>): string {
  const { project_id: project, kind, entity_id: entity, split_note_id: note, split_paper_id: paper } = args
  if (note && paper) invalid('分屏只能选一份材料')
  if ((note || paper || args.block || args.cursor !== undefined) && kind !== 'note') invalid('笔记定位参数仅适用于 note')
  if ((args.page && !paper && kind !== 'pdf') || (args.annotation && kind !== 'pdf')) invalid('请指定 PDF')
  if (note === entity) invalid('请选择另一篇笔记')
  const db = ctx.project!.db
  const tables = { note:'notes', idea:'ideas', task:'tasks', run:'runs', experiment:'experiments' } as const
  function check(type: typeof kind, key: string) {
    const found = type === 'pdf'
      ? db.prepare('SELECT 1 FROM project_papers WHERE project_id = ? AND paper_id = ?').get(project, key)
      : db.prepare('SELECT 1 FROM ' + tables[type] + ' WHERE id = ? AND deleted_at IS NULL').get(key)
    if (!found) throw appError(AppErrorCode.NotFound, '项目中没有此材料')
  }
  check(kind, entity)
  if (note) check('note', note)
  if (paper) check('pdf', paper)
  const params = new URLSearchParams()
  for (const [key,value] of Object.entries({
    page: args.page, annotation: args.annotation, cursor: args.cursor, block: args.block, q: args.query, offset: args.offset,
    studyPaper: paper, studyNote: note
  })) if (value !== undefined) params.set(key,String(value))
  const path = '/p/' + encodeURIComponent(project) + '/' + (kind === 'pdf' ? 'paper' : kind) +
    '/' + encodeURIComponent(entity) + (kind === 'pdf' ? '/pdf' : '')
  return path + (params.toString() ? '?' + params.toString() : '')
}

export const dashboardTools: ToolDefinition[] = [
  readTool({
    name: 'dashboard_get', title: '首页总览',
    description: '跨项目统计、最近动态、续接材料、置顶顺序和快速记录目标。inactive_days 仅筛选项目卡，不改变全局统计。',
    inputSchema: { refresh: z.boolean().optional(), inactive_days: natural.max(365).optional() },
    handler: async (ctx,args) => {
      const service = dashboard(ctx)
      const state = await readDesktop(ctx)
      const snapshot = service.load({ refresh: args.refresh })
      const active = new Set(snapshot.projects.filter(c=>!c.archived).map(c=>c.project.id))
      const pinned = [...new Set(state?.pinned.filter(key=>active.has(key)) ?? [])]
      const order = new Map(pinned.map((key,i)=>[key,i]))
      const cutoff = ctx.clock.now().getTime() - (args.inactive_days ?? 0)*86400000
      const projects = snapshot.projects.filter(c=> !args.inactive_days || (!c.archived && !c.degraded &&
        Date.parse((c.lastResearchActivityAt === undefined ? c.lastActivityAt : c.lastResearchActivityAt) ?? c.project.createdAt) <= cutoff))
        .sort((a,b)=>(order.get(a.project.id) ?? Infinity) - (order.get(b.project.id) ?? Infinity))
      return ok({ ...snapshot, projects, desktop_available: !!state, pinned_project_ids: pinned,
        capture_project_id: state?.capture && active.has(state.capture) ? state.capture : null,
        recent_work: state?.recent.filter(r=>active.has(r.projectId)) ?? [] })
    }
  }),
  readTool({
    name: 'dashboard_tasks', title: '全部待办',
    description: '按日期、项目或受阻状态筛选未完成任务。计数覆盖所选项目，游标固定日期基准。',
    inputSchema: {
      project_ids: pins.optional(), include_archived: z.boolean().optional(),
      group: z.enum(['all','overdue','today','upcoming','future','undated']).optional(),
      blocked: z.boolean().optional(), cursor: z.string().max(2000).optional(), limit: natural.min(1).max(200).optional()
    },
    handler(ctx,args) {
      const page = dashboard(ctx).tasks({ projectIds:args.project_ids, includeArchived:args.include_archived,
        blocked:args.blocked, group:args.group, cursor:args.cursor, limit:args.limit })
      return ok({ items: page.items.map(({projectId,projectName,archivedProject,...rest}) =>
        ({...rest,project_id:projectId,project_name:projectName,archived_project:archivedProject})),
        counts:page.counts, total:page.total, next_cursor:page.nextCursor, as_of:page.asOf, unavailable_projects:page.unavailableProjects })
    }
  }),
  writeTool({
    name:'dashboard_preferences_update', title:'更新首页偏好',
    description:'按给定顺序替换置顶列表，或设置快速记录默认项目。空数组取消全部置顶，null 清空默认项目。',
    inputSchema:{ pinned_project_ids: pins.optional(), capture_project_id:id.nullable().optional() },
    handler:async(ctx,args)=>{
      if (!args.pinned_project_ids && args.capture_project_id === undefined) invalid('请选择要更新的偏好')
      const active = new Set(dashboard(ctx).project.list().map(project=>project.id))
      const keys = [...new Set(args.pinned_project_ids)]
      if (keys.some(key=>!active.has(key)) || (args.capture_project_id && !active.has(args.capture_project_id))) {
        invalid('只可选择当前工作区的活动项目')
      }
      const state = await desktop(ctx,{op:'update', changes:{
        ...(args.pinned_project_ids ? {pinned:keys} : {}),
        ...(args.capture_project_id !== undefined ? {capture:args.capture_project_id} : {})
      }})
      return ok({pinned_project_ids:state.pinned,capture_project_id:state.capture})
    }
  }),
  writeTool({
    name:'dashboard_capture', title:'快速记录',
    description:'在指定项目创建任务、笔记或想法。默认记住目标项目。body_md 仅适用于笔记，column 和 week_plan 仅适用于任务。',
    inputSchema:{ project_id:id, kind:z.enum(['task','idea','note']), title:z.string().trim().min(1).max(200),
      body_md:z.string().max(200000).optional(), column:id.optional(), week_plan:z.string().max(16).optional(),
      remember:z.boolean().optional() },
    handler:async(ctx,args)=>{
      const {project_id:key, kind, title} = args
      if ((args.body_md !== undefined && kind !== 'note') || ((args.column || args.week_plan) && kind !== 'task')) invalid('记录类型与参数不符')
      const service = dashboard(ctx).project
      const entityId = kind === 'note' ? service.quickAddNote(key,{title,bodyMd:args.body_md},'mcp').noteId :
        kind === 'task' ? service.quickAddTask(key,{title,column:args.column,weekPlan:args.week_plan},'mcp').id :
          service.quickAddIdea(key,title,'mcp').id
      // The entity has committed. Never invite an agent to retry a successful write if a window closes.
      const remembered = args.remember !== false && await desktop(ctx,{op:'update',changes:{capture:key}}).then(()=>true,()=>false)
      return ok({project_id:key,kind,entity_id:entityId,remembered})
    }
  }),
  readTool({
    name:'project_resume',title:'续接研究',description:'返回会话、进展、最近材料、待办和被否决的想法。未传 positions 时使用桌面位置。',
    inputSchema:{project_id:id,positions:positionList.optional()},
    handler:async(ctx,args)=>ok({...dashboard(ctx).project.researchResume(args.project_id,await positionsFor(ctx,args.project_id,args.positions))})
  }),
  writeTool({
    name:'project_end_session',title:'结束本次研究',description:'保存下一步提醒、进展和阅读位置。可显式传入 positions 数组。',
    inputSchema:{project_id:id,reminder:reminderText,positions:positionList.optional()},
    handler:async(ctx,args)=>ok({...dashboard(ctx).project.endSession(args.project_id,args.reminder,await positionsFor(ctx,args.project_id,args.positions))})
  }),
  writeTool({
    name:'project_open_material',title:'在桌面打开材料',description:'打开本项目的指定材料。笔记可用 split_paper_id 或 split_note_id 分屏，PDF 可用 page 和 annotation 定位。',
    inputSchema:openMaterial.shape,
    handler:async(ctx,args)=>{
      const path = materialRoute(ctx,args)
      await desktop(ctx,{op:'open',path})
      return ok({path})
    }
  })
]
