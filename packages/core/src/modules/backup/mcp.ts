import { isAbsolute } from 'node:path'
import { z } from 'zod'
import { AppErrorCode, type BackupCommands, type BackupRequest } from '@researchos/shared'
import { appError } from '../../errors'
import type { Confirmations } from '../mcp/confirmations'
import type { ConfirmationEffect } from '../mcp/executors'
import { argsHash } from '../mcp/idempotency'
import { confirmTool, ok, pending, readTool, writeTool } from '../mcp/tools'
import type { HandlerContext, ToolDefinition } from '../mcp/types'
import { backupSchema, remoteSchema } from './s3'

type Command<K extends keyof BackupCommands> =
  (request: BackupCommands[K]['req']) => Promise<BackupCommands[K]['res']> | BackupCommands[K]['res']

/** Shares the desktop's lock, progress, dirty-buffer flush, keyring and scheduler. */
export interface BackupOperations {
  status: Command<'backup.status'>
  cancel: Command<'backup.cancel'>
  save: Command<'backup.save'>
  list: Command<'backup.list'>
  restore: Command<'backup.restore'>
  disable: Command<'backup.disable'>
  scheduled(): Promise<BackupRequest>
}

const titles = {
  backup_save: '创建 S3 工作区备份',
  backup_list: '读取 S3 恢复点',
  backup_restore: '在独立空目录恢复工作区',
  backup_schedule: '立即备份并启用定时备份',
  backup_disable: '停用定时备份并移除本机保存的备份凭据'
}
type Action = keyof typeof titles
const destination = {
  remote: remoteSchema.optional().describe('与 recovery 一起通过 --input - 提交。省略时使用本工作区已配置的计划'),
  recovery: backupSchema.shape.recovery.optional().describe('64 位十六进制恢复密钥，仅在当前进程内临时保留，使用标准输入')
}
const address = z.strictObject(destination)
const restore = address.extend({ id: z.string().uuid(), target: z.string().max(4096).refine(p=>isAbsolute(p) && !/[\x00-\x1f]/u.test(p)) })
const schedule = address.extend({ days: z.number().int().refine(n=>n===1 || n===7).describe('每天 1 或每周 7') })
type Payload = Partial<BackupRequest> & { days?: number; target?: string; id?: string }

export class BackupAccess {
  private readonly pendingKeys = new Map<string, { recovery: string; timer: ReturnType<typeof setTimeout> }>()
  constructor(
    private readonly resolve: () => BackupOperations,
    private readonly checkWrite: () => void
  ) {}

  get operations(): BackupOperations { return this.resolve() }

  discard(id: string): void {
    const record = this.pendingKeys.get(id)
    if (record) clearTimeout(record.timer)
    this.pendingKeys.delete(id)
  }

  dispose(): void {
    for (const item of this.pendingKeys.values()) clearTimeout(item.timer)
    this.pendingKeys.clear()
  }

  async request(ctx: HandlerContext, tool: Action, payload: Payload) {
    const { remote, recovery, ...other } = payload
    if (!!remote !== !!recovery) throw appError(AppErrorCode.InvalidArgument, 'remote 和 recovery 必须同时提供')
    if (this.pendingKeys.size >= 64) throw appError(AppErrorCode.InvalidArgument, '请先处理待确认的备份请求')
    const request = tool === 'backup_disable' ? undefined :
      remote && recovery ? { remote, recovery } : await this.operations.scheduled()
    this.checkWrite()
    // Never put a recovery key in the confirmation table, logs, workload or client response.
    const args = { ...other, ...(request ? { remote: request.remote } : {}) }
    const dest = request?.remote
    const summary = [
      titles[tool], dest && (dest.endpoint || 'AWS S3') + ' · ' + dest.bucket + '/' + dest.prefix,
      dest && (dest.region + ' · ' + dest.profile), other.id, other.target, other.days && ('每 ' + other.days + ' 天')
    ].filter(Boolean).join(' · ')
    const queue = ctx.services.confirmations as Confirmations
    const row = queue.enqueue(ctx.principal, {
      tool, title: titles[tool], summary, args, argsHash: argsHash(args), traceId: ctx.traceId
    })
    if (request) {
      const timer = setTimeout(() => this.pendingKeys.delete(row.id), Math.max(1, Date.parse(row.expiresAt) - ctx.clock.now().getTime()))
      timer.unref()
      this.pendingKeys.set(row.id, { recovery: request.recovery, timer })
    }
    return pending({ confirmation_id: row.id, expires_at: row.expiresAt })
  }

  readonly execute: ConfirmationEffect = async ({ confirmation, args }) => {
    const record = this.pendingKeys.get(confirmation.id)
    this.discard(confirmation.id)
    this.checkWrite()
    const tool = confirmation.tool
    if (tool === 'backup_disable') {
      await this.operations.disable()
      return { disabled: true }
    }
    if (!record) throw appError(AppErrorCode.Conflict, '备份请求已失效，请重新提交')
    const input = { ...args, recovery: record.recovery }
    if (tool === 'backup_restore') {
      const { target, id, ...access } = restore.parse(input)
      return this.operations.restore({ ...backupSchema.parse(access), id, target })
    }
    if (tool === 'backup_list') return { items: await this.operations.list(backupSchema.parse(input)) }
    if (tool === 'backup_schedule') {
      const { days, ...access } = schedule.parse(input)
      return { ...await this.operations.save({ ...backupSchema.parse(access), days }), days }
    }
    if (tool === 'backup_save') return { ...await this.operations.save(backupSchema.parse(input)) }
    throw appError(AppErrorCode.InvalidArgument, '不支持的备份操作')
  }
}

function access(ctx: HandlerContext): BackupAccess {
  const runtime = ctx.services['backup.runtime'] as BackupAccess | undefined
  if (!runtime) throw appError(AppErrorCode.NotWorkspace, '备份服务未就绪')
  return runtime
}

function approval<T extends z.ZodRawShape>(name: Action, inputSchema: T): ToolDefinition {
  return confirmTool({
    name, title: titles[name], description: titles[name] + '。需在桌面确认，使用 confirmation get 查询结果。', inputSchema,
    handler: (ctx, args) => access(ctx).request(ctx, name, args as Payload)
  })
}

export const backupTools: ToolDefinition[] = [
  readTool({
    name: 'backup_status', title: '备份进度', description: '查看本工作区的备份进度、计划与最近状态，不读取密钥。', inputSchema: {},
    handler: async ctx => ok({ ...await access(ctx).operations.status() })
  }),
  writeTool({
    name: 'backup_cancel', title: '取消当前备份操作', description: '请求中止本工作区正在运行的备份或恢复操作。', inputSchema: {},
    handler: async ctx => {
      const ops = access(ctx).operations
      const { running } = await ops.status()
      if (running) await ops.cancel()
      return ok({ cancellation_requested: running })
    }
  }),
  approval('backup_save', destination),
  approval('backup_list', destination),
  approval('backup_restore', restore.shape),
  approval('backup_schedule', schedule.shape),
  approval('backup_disable', {})
]
