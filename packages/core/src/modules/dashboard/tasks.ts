import { AppError, AppErrorCode, type DashboardTask, type DashboardTaskCounts, type DashboardTasksPage, type DashboardTasksQuery } from '@researchos/shared'
import { dayStamp } from '../../clock'
import type { ProjectService } from '../project/service'

export const OPEN_TASKS_CONDITION = 't.deleted_at IS NULL AND t.archived_at IS NULL AND t.completed_at IS NULL AND NOT EXISTS (SELECT 1 FROM task_columns c WHERE c.name=t."column" AND c.is_done=1)'

export function localDay(now: Date, offset: number): string {
  return dayStamp(Date.UTC(now.getFullYear(), now.getMonth(), now.getDate() + offset))
}
interface Cursor { asOf:string; flag:number; deadline:string; projectId:string; id:string; filter:string }
function parseCursor(raw:string|undefined,filter:string):Cursor|undefined {
  if(!raw) return undefined
  try {
    const cursor=JSON.parse(Buffer.from(raw,'base64url').toString()) as Cursor
    if(cursor.filter!==filter || !/^\d{4}-\d{2}-\d{2}$/.test(cursor.asOf) || ![0,1].includes(cursor.flag) || typeof cursor.deadline!=='string' || typeof cursor.projectId!=='string' || typeof cursor.id!=='string') throw new Error()
    return cursor
  } catch {throw new AppError(AppErrorCode.InvalidArgument,'Invalid task cursor')}
}
const nil = (date:string|null):number => date ? 0:1
function order(a:DashboardTask,b:DashboardTask):number {
  return nil(a.deadline)-nil(b.deadline) || (a.deadline??'').localeCompare(b.deadline??'') || a.projectId.localeCompare(b.projectId) || a.id.localeCompare(b.id)
}
export function readDashboardTasks(service:ProjectService,now:Date,query:DashboardTasksQuery):DashboardTasksPage {
  const filter=JSON.stringify([query.group??'all',query.blocked??null,[...new Set(query.projectIds??[])].sort(),query.includeArchived===true])
  const cursor=parseCursor(query.cursor,filter)
  const asOf=cursor?.asOf??localDay(now,0)
  const day=new Date(asOf+'T12:00:00')
  const end=localDay(day,7)
  const counts:DashboardTaskCounts={all:0,overdue:0,today:0,upcoming:0,future:0,undated:0,blocked:0}
  const limit=Math.min(200,Math.max(1,query.limit??50))
  const projects=service.list({includeArchived:query.includeArchived===true}).filter(project=>query.projectIds===undefined || query.projectIds.includes(project.id))
  const unavailableProjects:DashboardTasksPage['unavailableProjects']=[]
  let total=0
  const items:DashboardTask[]=[]
  const group=query.group??'all'
  const conditions={all:['1=1',[]],overdue:["NULLIF(t.deadline,'') < ?",[asOf]],today:['t.deadline=?',[asOf]],upcoming:['t.deadline BETWEEN ? AND ?',[asOf,end]],future:['t.deadline > ?',[end]],undated:["NULLIF(t.deadline,'') IS NULL",[]]} as const
  const [groupWhere, groupArgs]=conditions[group]
  const scoped=OPEN_TASKS_CONDITION+' AND '+groupWhere+(query.blocked===undefined?'':' AND t.blocked = ?')
  const args:unknown[]=[...groupArgs,...(query.blocked===undefined?[]:[query.blocked?1:0])]
  for(const project of projects) {
    try {
      const db=service.workspace.project(project.id).db
      const numbers=db.prepare("SELECT count(*) AS n, coalesce(sum(NULLIF(t.deadline,'') < ?),0) overdue, coalesce(sum(t.deadline=?),0) today, coalesce(sum(t.deadline BETWEEN ? AND ?),0) upcoming, coalesce(sum(t.deadline > ?),0) future, coalesce(sum(NULLIF(t.deadline,'') IS NULL),0) undated, coalesce(sum(t.blocked=1),0) blocked FROM tasks t WHERE "+OPEN_TASKS_CONDITION).get(asOf,asOf,asOf,end,end) as Omit<DashboardTaskCounts,'all'>&{n:number}
      const filteredCount=db.prepare('SELECT count(*) n FROM tasks t WHERE '+scoped).get(...args) as {n:number}
      const cursorWhere=cursor ? " AND (NULLIF(t.deadline,'') IS NULL,coalesce(t.deadline,''),?,t.id) > (?,?,?,?)" : ''
      const params=cursor?[...args,project.id,cursor.flag,cursor.deadline,cursor.projectId,cursor.id,limit+1]:[...args,limit+1]
      const rows=db.prepare("SELECT id,title,NULLIF(deadline,'') deadline,blocked FROM tasks t WHERE "+scoped+cursorWhere+" ORDER BY NULLIF(t.deadline,'') IS NULL,coalesce(t.deadline,''),t.id LIMIT ?").all(...params) as Array<{id:string;title:string;deadline:string|null;blocked:number}>
      counts.all+=numbers.n
      for(const key of ['overdue','today','upcoming','future','undated','blocked'] as const) counts[key]+=numbers[key]
      total+=filteredCount.n
      items.push(...rows.map(row=>({...row,blocked:row.blocked===1,projectId:project.id,projectName:project.name,archivedProject:project.status==='archived'})))
    } catch {unavailableProjects.push({id:project.id,name:project.name})}
  }
  items.sort(order)
  const page=items.slice(0,limit)
  const last=page.at(-1)
  const nextCursor=items.length>limit&&last ? Buffer.from(JSON.stringify({asOf,flag:nil(last.deadline),deadline:last.deadline??'',projectId:last.projectId,id:last.id,filter} satisfies Cursor)).toString('base64url'):null
  return {items:page,counts,total,nextCursor,asOf,unavailableProjects}
}