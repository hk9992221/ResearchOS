import { z } from 'zod'

import { AppErrorCode, type JsonObject } from '@researchos/shared'

import { argsHash } from '../mcp/idempotency'
import {
  jobQueued,
  jobTool,
  ok,
  pending,
  readTool,
  runHandler,
  stripIdempotencyKey,
  toolError,
  confirmTool,
  writeTool
} from '../mcp/tools'
import type { HandlerContext, ProgressReporter, ToolDefinition } from '../mcp/types'
import type { ConfirmationEffect } from '../mcp/executors'

import type { DigestView, GenerateOutcomeView, ReportPageView, ReportView } from './context'
import type { WeeklyService } from './service'
import { periodFromDates } from './period'
import { MAX_CONTENT_BYTES } from './store'
import type {
  ConfirmInput,
  Violation,
  CreateReportInput,
  ExportInput,
  ExportResult,
  GenerateInput,
  ListReportsInput,
  UpdateContentInput,
  WeeklyPeriod
} from './types'

/**
 * The weekly-review MCP tools of the catalog (`report_*`).
 *
 * Names, categories and annotations match docs/mcp-tools-catalog.json. Every
 * write, confirm and writing-job tool declares a required `idempotency_key`
 * through `writeTool`/`confirmTool`/`jobTool` (defect 5); errors stay typed
 * AppErrors because every handler runs inside `runHandler`.
 */

/** Services-bag key the composition root uses to hand over the runtime. */
export const WEEKLY_RUNTIME_KEY = 'weekly.runtime'

export const WEEKLY_TOOL_NAMES = [
  'report_list',
  'report_get',
  'report_create',
  'report_generate',
  'report_edit',
  'report_update',
  'report_confirm',
  'report_delete',
  'report_export',
  'report_digest',
  'report_context',
  'report_validate',
  'report_summary'
] as const

export interface WeeklyJobSubmitRequest {
  tool: string
  projectId: string
  clientId: string
  readOnly: boolean
  params: JsonObject
  traceId: string
  signal: AbortSignal
  run: (context: { signal: AbortSignal; progress: ProgressReporter }) => Promise<unknown>
}

export interface WeeklyJobPort {
  submit(request: WeeklyJobSubmitRequest): Promise<{ jobId: string }>
}

export interface WeeklyConfirmationRequest {
  tool: string
  args: JsonObject
  argsHash: string
  title: string
  summary: string
  impact?: JsonObject
  projectId: string
  traceId: string
}

export interface WeeklyConfirmationPort {
  enqueue(
    principal: HandlerContext['principal'],
    request: WeeklyConfirmationRequest
  ): { id: string; expiresAt: string }
}

export interface WeeklyMcpRuntime {
  service(projectId: string): WeeklyToolService
  jobs: WeeklyJobPort
  confirmations?: WeeklyConfirmationPort
}

/** The service methods the tools call; `WeeklyService` satisfies it. */
export interface WeeklyToolService {
  currentPeriod(): WeeklyPeriod
  listReports(input: ListReportsInput): ReportPageView
  getReport(reportId: string): ReportView
  writingContext: WeeklyService['writingContext']
  digest(period?: WeeklyPeriod, maxEvents?: number): DigestView
  validate(reportId: string): Violation[]
  confirm(input: ConfirmInput): ReportView
  createReport(input: CreateReportInput): ReportView
  generate(input: GenerateInput): Promise<GenerateOutcomeView>
  updateContent(input: UpdateContentInput): ReportView
  deleteReport(reportId: string, actor?: 'user' | 'mcp'): void
  export(input: ExportInput): ExportResult
}

function runtimeOf(ctx: HandlerContext): WeeklyMcpRuntime {
  const runtime = ctx.services[WEEKLY_RUNTIME_KEY]
  if (runtime === undefined) {
    throw toolError(AppErrorCode.Internal, 'weekly runtime is not wired', { traceId: ctx.traceId })
  }
  return runtime as WeeklyMcpRuntime
}

function confirmationsOf(runtime: WeeklyMcpRuntime): WeeklyConfirmationPort {
  if (runtime.confirmations === undefined) {
    throw toolError(AppErrorCode.Internal, 'weekly: confirmation service is not configured', {
      port: 'confirmations'
    })
  }
  return runtime.confirmations
}

/** Reads arguments as a plain record; the Zod parse below owns validation. */
function recordOf(args: unknown): Record<string, unknown> {
  return args as Record<string, unknown>
}

function requireIdempotency(ctx: HandlerContext, args: Record<string, unknown>): string {
  const fromArgs = args.idempotency_key
  const key = ctx.idempotencyKey ?? (typeof fromArgs === 'string' ? fromArgs : null)
  if (key === null || key.trim() === '') {
    throw toolError(AppErrorCode.InvalidArgument, 'idempotency_key is required for write tools', {
      field: 'idempotency_key'
    })
  }
  if (key.length > 128) {
    throw toolError(AppErrorCode.InvalidArgument, 'idempotency_key exceeds 128 characters', {
      field: 'idempotency_key'
    })
  }
  return key
}

const projectIdSchema = z.string().min(1).describe('项目 ID')
const reportIdSchema = z.string().min(1).describe('周报 ID')

const listInput = z
  .object({
    project_id: projectIdSchema,
    status: z.array(z.enum(['draft', 'confirmed'])).optional(),
    from: z.string().length(10).optional(),
    to: z.string().length(10).optional(),
    limit: z.number().int().min(1).max(100).optional().describe('每页条数，默认 20，上限 100'),
    cursor: z.string().optional().describe('上一页返回的 next_cursor')
  })
  .strict()

const getInput = z.object({ project_id: projectIdSchema, report_id: reportIdSchema }).strict()
const planSchema = z.strictObject({
  expectedUpdatedAt: z.string().min(1).max(64),
  expectedHash: z.string().min(1).max(128),
  targetWeek: z.string().regex(/^\d{4}-W\d{2}$/),
  carryOver: z.array(z.strictObject({ taskId: z.uuidv7(), expectedUpdatedAt: z.string().min(1).max(64) })).max(1000),
  newTasks: z.array(z.strictObject({ clientId: z.string().min(1).max(64), title: z.string().trim().min(1).max(200) })).max(100).optional()
})
const confirmInput = getInput.extend({
  ack_fingerprints: z.array(z.string().min(1)).max(200).optional(),
  ack_notes: z.record(z.string(), z.string().max(2000)).optional(),
  plan: planSchema.optional()
})
const confirmationArgs = confirmInput.omit({ project_id: true }).extend({
  expected_updated_at: z.string().optional(),
  expected_hash: z.string().optional()
})
const digestInput = z.strictObject({
  project_id: projectIdSchema,
  period_start: z.string().length(10).optional(),
  period_end: z.string().length(10).optional(),
  max_events: z.number().int().min(1).max(10000).optional()
})
const contextInput = digestInput.extend({
  skill_id: z.string().min(1).max(128).optional().describe('周报写作规范 ID，省略使用工作区默认')
})
const summaryInput = z.strictObject({
  project_ids: z.array(projectIdSchema).min(1).max(100),
  period_start: z.string().length(10),
  period_end: z.string().length(10),
  kind: z.enum(['month', 'quarter', 'meeting']).optional()
})

const createInput = z
  .object({
    project_id: projectIdSchema,
    period_start: z.string().length(10).describe('周期开始日期 YYYY-MM-DD'),
    period_end: z.string().length(10).describe('周期结束日期 YYYY-MM-DD'),
    content_md: z.string().max(512 * 1024).optional().describe('可选 Markdown 正文，最多 512 KiB')
  })
  .strict()
const generateInput = z
  .object({
    project_id: projectIdSchema,
    report_id: reportIdSchema,
    replace: z.boolean().optional().describe('是否覆盖已有内容，默认 false'),
    skill_id: z.string().optional().describe('写作 Skill ID，省略使用工作区默认')
  })
  .strict()
const replacement = z.strictObject({
  old_string: z.string().min(1).max(MAX_CONTENT_BYTES).describe('精确匹配的原文，保留空格和换行'),
  new_string: z.string().max(MAX_CONTENT_BYTES).describe('替换文本，空字符串表示删除'),
  replace_all: z.boolean().optional().describe('全部替换不重叠的匹配，默认只允许唯一匹配')
})
const editInput = getInput.extend({
  expected_updated_at: z.string().min(1).max(64).describe('最近读取的周报 updated_at'),
  ...replacement.partial().shape,
  edits: z.array(replacement).min(1).max(100).optional().describe('按顺序执行的替换列表，与顶层替换参数互斥')
})

function replacements(input: z.infer<typeof editInput>) {
  const { old_string, new_string, replace_all, edits } = input
  if (edits !== undefined) {
    if (old_string !== undefined || new_string !== undefined || replace_all !== undefined) {
      throw toolError(AppErrorCode.InvalidArgument, 'edits 与单项替换参数不能混用')
    }
    return edits
  }
  if (old_string === undefined || new_string === undefined) {
    throw toolError(AppErrorCode.InvalidArgument, '请提供 old_string 和 new_string，或 edits')
  }
  return [{ old_string, new_string, replace_all }]
}

function applyEdits(body: string, edits: z.infer<typeof replacement>[]) {
  let total = 0
  for (const [index, edit] of edits.entries()) {
    const { old_string: before, new_string: after, replace_all: all } = edit
    const first = body.indexOf(before)
    if (first < 0 || (!all && body.indexOf(before, first + 1) >= 0)) {
      const reason = first < 0 ? '未找到原文' : '原文不唯一，请补充上下文或使用 replace_all'
      throw toolError(AppErrorCode.Conflict, '第 ' + (index + 1) + ' 项' + reason, {
        reason: first < 0 ? 'report.edit_not_found' : 'report.edit_ambiguous', edit_index: index
      })
    }
    let count = 1
    if (all) {
      let pos = first
      while ((pos = body.indexOf(before, pos + before.length)) >= 0) count++
    }
    // Check growth before allocating the expanded text. Return literal Markdown, including $&.
    if (Buffer.byteLength(body) + count * (Buffer.byteLength(after) - Buffer.byteLength(before)) > MAX_CONTENT_BYTES) {
      throw toolError(AppErrorCode.InvalidArgument, '正文超过 512 KiB', {
        reason: 'report.content_too_large', edit_index: index
      })
    }
    body = body.replaceAll(before, () => after)
    total += count
  }
  return { body, total }
}

const updateInput = z
  .object({
    project_id: projectIdSchema,
    report_id: reportIdSchema,
    content_md: z.string().max(512 * 1024).describe('Markdown 正文'),
    expected_updated_at: z.string().optional().describe('并发令牌 RFC3339')
  })
  .strict()
const exportInput = z
  .object({
    project_id: projectIdSchema,
    report_id: reportIdSchema,
    dest_dir: z.string().optional().describe('目标目录（绝对路径，可省略）'),
    format: z.enum(['md', 'html']).describe('导出格式')
  })
  .strict()

function projectIdOf(ctx: HandlerContext, input: { project_id: string }): string {
  if (ctx.projectId !== null && ctx.projectId !== input.project_id) {
    throw toolError(AppErrorCode.InvalidArgument, 'project_id 与请求上下文不一致', {
      field: 'project_id'
    })
  }
  return input.project_id
}

function parsePeriod(
  input: { period_start: string; period_end: string },
  timeZone: string
): WeeklyPeriod {
  try {
    return periodFromDates(input.period_start, input.period_end, timeZone)
  } catch (error) {
    throw toolError(
      AppErrorCode.InvalidArgument,
      error instanceof Error ? error.message : 'period is invalid',
      { field: 'period_start' }
    )
  }
}

function cursorOffset(raw: string | undefined): number {
  if (raw === undefined || raw === '') return 0
  if (!/^\d+$/.test(raw)) {
    throw toolError(AppErrorCode.InvalidArgument, 'cursor is invalid', { field: 'cursor' })
  }
  return Number.parseInt(raw, 10)
}

/** One report without the body, for list/get metadata payloads. */
export function reportView(report: ReportView): Record<string, unknown> {
  return {
    report_id: report.reportId,
    period_start: report.periodStart,
    period_end: report.periodEnd,
    title: report.title,
    content_hash: report.contentHash,
    status: report.status,
    meta: report.meta,
    plan_review: report.planReview,
    confirmed_at: report.confirmedAt,
    deleted_at: report.deletedAt,
    created_at: report.createdAt,
    updated_at: report.updatedAt
  }
}

function summaryView(summary: ReportPageView['items'][number]): Record<string, unknown> {
  return {
    report_id: summary.reportId,
    title: summary.title,
    period_start: summary.periodStart,
    period_end: summary.periodEnd,
    status: summary.status,
    excerpt: summary.excerpt,
    updated_at: summary.updatedAt,
    confirmed_at: summary.confirmedAt,
    deleted_at: summary.deletedAt
  }
}

async function submitJob(
  ctx: HandlerContext,
  runtime: WeeklyMcpRuntime,
  tool: string,
  projectId: string,
  options: { readOnly: boolean; params: JsonObject },
  run: (context: { signal: AbortSignal; progress: ProgressReporter }) => Promise<unknown>
): Promise<{ jobId: string }> {
  return runtime.jobs.submit({
    tool,
    projectId,
    clientId: ctx.principal.clientId,
    readOnly: options.readOnly,
    params: options.params,
    traceId: ctx.traceId,
    signal: ctx.signal,
    run
  })
}

function digestPeriod(input: z.infer<typeof digestInput>, service: WeeklyToolService) {
  const { period_start, period_end } = input
  if (period_start === undefined && period_end === undefined) return undefined
  if (period_start === undefined || period_end === undefined) {
    throw toolError(AppErrorCode.InvalidArgument, 'Provide both period dates')
  }
  return parsePeriod({ period_start, period_end }, service.currentPeriod().timeZone)
}

export const weeklyTools: readonly ToolDefinition[] = [
  readTool({
    name: 'report_context',
    title: '周报写作材料',
    description: '按起止日期（含首尾，省略两者使用默认周）读取项目、分节活动、受阻与计划、写作规范、模板和已有周报版本。不会调用模型或写入。用 report_create 携带 content_md 保存新草稿。',
    inputSchema: contextInput.shape,
    handler: (ctx, args) => runHandler(() => {
      const input = contextInput.parse(stripIdempotencyKey(recordOf(args)))
      const service = runtimeOf(ctx).service(projectIdOf(ctx, input))
      return ok(service.writingContext(digestPeriod(input, service), input.max_events, input.skill_id))
    }, ctx.traceId)
  }),
  readTool({
    name: 'report_digest',
    title: 'Weekly activity digest',
    description: 'Read activity, blocked tasks and next-week planning candidates for a period.',
    inputSchema: digestInput.shape,
    handler(ctx, args) {
      const input = digestInput.parse(stripIdempotencyKey(recordOf(args)))
      const service = runtimeOf(ctx).service(projectIdOf(ctx, input))
      const period = digestPeriod(input, service)
      return ok({ digest: service.digest(period, input.max_events) })
    }
  }),
  readTool({
    name: 'report_validate',
    title: 'Validate weekly report',
    description: 'Read report validation findings before requesting confirmation.',
    inputSchema: getInput.shape,
    handler(ctx, args) {
      const input = getInput.parse(stripIdempotencyKey(recordOf(args)))
      const violations = runtimeOf(ctx).service(projectIdOf(ctx, input)).validate(input.report_id)
      return ok({ violations, ok: violations.every(violation => violation.ack !== undefined) })
    }
  }),
  readTool({
    name: 'report_summary',
    title: 'Cross-project period summary',
    description: 'Collect confirmed reports overlapping an inclusive date interval for selected projects.',
    inputSchema: summaryInput.shape,
    handler(ctx, args) {
      const input = summaryInput.parse(stripIdempotencyKey(recordOf(args)))
      if (ctx.projectId !== null && (input.project_ids.length !== 1 || input.project_ids[0] !== ctx.projectId)) throw toolError(AppErrorCode.InvalidArgument, 'Project scope mismatch')
      parsePeriod(input, 'UTC')
      const rows = [...new Set(input.project_ids)].map(projectId => {
        const project = ctx.global.db.prepare('SELECT id, name FROM projects WHERE id = ?').get(projectId) as { id: string; name: string } | undefined
        if (!project) throw toolError(AppErrorCode.NotFound, 'Project not found', { project_id: projectId })
        try {
          const service = runtimeOf(ctx).service(projectId)
          const reports: ReportView[] = []
          const seen = new Set<string>()
          for (let page = 1; ; page++) {
            const result = service.listReports({ status: ['confirmed'], to: input.period_end, page, pageSize: 100, order: 'period_start' })
            for (const item of result.items) {
              if (item.periodEnd < input.period_start || seen.has(item.reportId)) continue
              seen.add(item.reportId)
              const report = service.getReport(item.reportId)
              if (report.status === 'confirmed' && !report.deletedAt) reports.push(report)
            }
            if (page * result.pageSize >= result.total || result.items.length === 0) break
          }
          return { project, reports: reports.map(report => ({ ...reportView(report), title: report.title, period_start: report.periodStart, period_end: report.periodEnd, content_md: report.contentMd })), error: null }
        } catch (error) {
          return { project, reports: [], error: error instanceof Error ? error.message : String(error) }
        }
      })
      const title = ({ month: 'Monthly summary', quarter: 'Quarterly summary', meeting: 'Meeting summary' })[input.kind ?? 'month']
      const markdown = ['# ' + title, ...rows.flatMap(row => ['## ' + row.project.name, ...(row.reports.length
        ? row.reports.map(report => '### ' + report.title + ' (' + report.period_start + ' – ' + report.period_end + ')\n\n' + report.content_md)
        : [row.error ? 'Unavailable' : 'No confirmed reports'])])].join('\n\n')
      const escape = (value: string) => value.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;')
      return ok({ rows, markdown, html: '<!doctype html><html><meta charset="utf-8"><title>' + escape(title) + '</title><body><pre style="white-space:pre-wrap">' + escape(markdown) + '</pre></body></html>' })
    }
  }),
  readTool({
    name: 'report_list',
    title: '周报列表',
    description: '列出项目周报，按周期倒序。',
    inputSchema: listInput.shape,
    handler: (ctx, args) =>
      runHandler(() => {
        const input = listInput.parse(stripIdempotencyKey(recordOf(args)))
        const projectId = projectIdOf(ctx, input)
        const offset = cursorOffset(input.cursor)
        const limit = input.limit ?? 20
        const page = runtimeOf(ctx)
          .service(projectId)
          .listReports({ status: input.status, from: input.from, to: input.to, page: Math.floor(offset / limit) + 1, pageSize: limit })
        const next = offset + page.items.length < page.total ? String(offset + page.items.length) : null
        return ok({
          items: page.items.map(summaryView),
          total: page.total,
          next_cursor: next
        })
      }, ctx.traceId)
  }),

  readTool({
    name: 'report_get',
    title: '周报详情',
    description: '返回周报元数据与 Markdown 正文。',
    inputSchema: getInput.shape,
    handler: (ctx, args) =>
      runHandler(() => {
        const input = getInput.parse(stripIdempotencyKey(recordOf(args)))
        const projectId = projectIdOf(ctx, input)
        const report = runtimeOf(ctx).service(projectId).getReport(input.report_id)
        return ok({ report: reportView(report), content_md: report.contentMd })
      }, ctx.traceId)
  }),

  writeTool({
    name: 'report_create',
    title: '创建周报',
    description: '创建周报草稿，可直接提交手写或外部生成的 Markdown。已有周报不会被覆盖。',
    inputSchema: createInput.shape,
    handler: (ctx, args) =>
      runHandler(() => {
        const raw = recordOf(args)
        requireIdempotency(ctx, raw)
        const input = createInput.parse(stripIdempotencyKey(raw))
        const projectId = projectIdOf(ctx, input)
        const service = runtimeOf(ctx).service(projectId)
        const period = parsePeriod(input, service.currentPeriod().timeZone)
        const report = service.createReport({ period, contentMd: input.content_md, actor: 'mcp' })
        return ok({ report_id: report.reportId, status: report.status, updated_at: report.updatedAt, content_hash: report.contentHash })
      }, ctx.traceId)
  }),

  jobTool({
    name: 'report_generate',
    title: '生成周报草稿',
    description: '依据活动汇总生成周报 draft（AI 不可用时降级为确定性骨架）。返回 job_id。',
    readOnly: false,
    inputSchema: {
      project_id: projectIdSchema,
      report_id: reportIdSchema,
      replace: z.boolean().optional().describe('是否覆盖已有内容，默认 false'),
      skill_id: z.string().optional().describe('写作 Skill ID，省略使用工作区默认')
    },
    handler: (ctx, args) =>
      runHandler(async () => {
        const raw = recordOf(args)
        const key = requireIdempotency(ctx, raw)
        const input = generateInput.parse(stripIdempotencyKey(raw))
        const projectId = projectIdOf(ctx, input)
        const runtime = runtimeOf(ctx)
        const service = runtime.service(projectId)
        const replace = input.replace === true
        if (replace) {
          const current = service.getReport(input.report_id)
          if (current.contentMd.trim() !== '') {
            // Spec §4.8: overwriting existing content is an in-app decision,
            // so this variant is a confirmation, not a job.
            const request = { report_id: input.report_id, replace, skill_id: input.skill_id ?? '',
              expected_updated_at: current.updatedAt, expected_hash: current.contentHash }
            const impact: JsonObject = {
              report_id: input.report_id,
              status: current.status,
              content_hash: current.contentHash
            }
            const confirmation = confirmationsOf(runtime).enqueue(ctx.principal, {
              tool: 'report_generate',
              args: request,
              argsHash: argsHash(request),
              title: '重新生成周报',
              summary: `覆盖周报《${current.title}》的现有正文（重新生成会替换全部内容）。`,
              impact,
              projectId,
              traceId: ctx.traceId
            })
            return pending({
              confirmation_id: confirmation.id,
              expires_at: confirmation.expiresAt,
              title: '重新生成周报',
              summary: `覆盖周报《${current.title}》的现有正文。`,
              impact
            })
          }
        }
        const job = await submitJob(
          ctx,
          runtime,
          'report_generate',
          projectId,
          {
            readOnly: false,
            params: {
              report_id: input.report_id,
              replace,
              skill_id: input.skill_id ?? '',
              idempotency_key: key
            }
          },
          async ({ progress }) => {
            progress(10, '汇总活动')
            const outcome = await service.generate({
              reportId: input.report_id,
              replace,
              actor: 'mcp',
              skillId: input.skill_id,
              progress: (done, total, section) => {
                if (total <= 0) return
                progress(
                  10 + Math.round((done / total) * 80),
                  section === '' ? '写入草稿' : `生成分区 ${section}`
                )
              }
            })
            progress(95, '写入草稿')
            return {
              report_id: outcome.report.reportId,
              status: outcome.report.status,
              updated_at: outcome.report.updatedAt
            }
          }
        )
        return jobQueued({ job_id: job.jobId, poll_after_ms: 1000 })
      }, ctx.traceId)
  }),

  writeTool({
    name: 'report_edit',
    title: '局部修改周报草稿',
    description: '修改已有草稿优先用此工具。传 old_string 和 new_string 或 edits 数组，按顺序精确替换。默认只匹配唯一原文，任一项失败则全部取消。返回替换次数及新版本。',
    inputSchema: editInput.shape,
    handler: (ctx, args) =>
      runHandler(() => {
        const raw = recordOf(args)
        requireIdempotency(ctx, raw)
        const input = editInput.parse(stripIdempotencyKey(raw))
        const edits = replacements(input)
        const service = runtimeOf(ctx).service(projectIdOf(ctx, input))
        const current = service.getReport(input.report_id)
        if (current.deletedAt !== null) throw toolError(AppErrorCode.EntityDeleted, '周报已删除')
        if (current.status !== 'draft') {
          throw toolError(AppErrorCode.Conflict, '已确认周报不可编辑', { reason: 'report.confirmed_read_only' })
        }
        if (current.updatedAt !== input.expected_updated_at) {
          throw toolError(AppErrorCode.Conflict, '周报已更新，请重新读取', {
            reason: 'report.content_conflict', updated_at: current.updatedAt
          })
        }
        const { body, total } = applyEdits(current.contentMd, edits)
        const saved = service.updateContent({
          reportId: current.reportId, contentMd: body, actor: 'mcp',
          expectedHash: current.contentHash, expectedUpdatedAt: input.expected_updated_at
        })
        return ok({
          report_id: saved.reportId, status: saved.status, updated_at: saved.updatedAt,
          content_hash: saved.contentHash, replacements: total
        })
      }, ctx.traceId)
  }),

  writeTool({
    name: 'report_update',
    title: '全文替换周报草稿',
    description: '仅在明确要求替换整篇草稿时使用。局部修改请用 report_edit。建议带 expected_updated_at 检查版本。',
    inputSchema: {
      project_id: projectIdSchema,
      report_id: reportIdSchema,
      content_md: z.string().max(512 * 1024).describe('Markdown 正文'),
      expected_updated_at: z.string().optional().describe('并发令牌 RFC3339')
    },
    handler: (ctx, args) =>
      runHandler(() => {
        const raw = recordOf(args)
        requireIdempotency(ctx, raw)
        const input = updateInput.parse(stripIdempotencyKey(raw))
        const projectId = projectIdOf(ctx, input)
        const service = runtimeOf(ctx).service(projectId)
        const current = input.expected_updated_at === undefined ? service.getReport(input.report_id) : undefined
        const report = service.updateContent({
          reportId: input.report_id,
          contentMd: input.content_md,
          expectedUpdatedAt: input.expected_updated_at,
          expectedHash: current?.contentHash,
          actor: 'mcp'
        })
        return ok({ report: reportView(report) })
      }, ctx.traceId)
  }),

  confirmTool({
    name: 'report_confirm',
    title: '确认周报',
    description: '请求确认周报。工具只入队，必须在应用内人工批准后以 actor=user 执行。',
    inputSchema: confirmInput.shape,
    handler: (ctx, args) =>
      runHandler(() => {
        const raw = recordOf(args)
        requireIdempotency(ctx, raw)
        const input = confirmInput.parse(stripIdempotencyKey(raw))
        const projectId = projectIdOf(ctx, input)
        const runtime = runtimeOf(ctx)
        const report = runtime.service(projectId).getReport(input.report_id)
        const preview =
          report.contentMd.length > 4000
            ? `${report.contentMd.slice(0, 4000)}\n…（预览已截断）`
            : report.contentMd
        const impact: JsonObject = {
          report_id: report.reportId,
          period_start: report.periodStart,
          period_end: report.periodEnd,
          status: report.status,
          preview_md: preview,
          plan: input.plan ?? null,
          ack_fingerprints: input.ack_fingerprints ?? [],
          ack_notes: input.ack_notes ?? {}
        }
        const request: JsonObject = {
          report_id: input.report_id,
          expected_updated_at: report.updatedAt,
          expected_hash: report.contentHash,
          ...(input.ack_fingerprints === undefined ? {} : { ack_fingerprints: input.ack_fingerprints }),
          ...(input.ack_notes === undefined ? {} : { ack_notes: input.ack_notes }),
          ...(input.plan === undefined ? {} : { plan: input.plan })
        }
        const summary = `确认周报《${report.title}》，确认后正文只读。`
        const confirmation = confirmationsOf(runtime).enqueue(ctx.principal, {
          tool: 'report_confirm',
          args: request,
          argsHash: argsHash(request),
          title: '确认周报',
          summary,
          impact,
          projectId,
          traceId: ctx.traceId
        })
        return pending({
          confirmation_id: confirmation.id,
          expires_at: confirmation.expiresAt,
          title: '确认周报',
          summary,
          impact
        })
      }, ctx.traceId)
  }),

  writeTool({
    name: 'report_delete',
    title: '删除周报',
    description: '软删除周报（进入回收站）。',
    annotations: { destructiveHint: true },
    inputSchema: { project_id: projectIdSchema, report_id: reportIdSchema },
    handler: (ctx, args) =>
      runHandler(() => {
        const raw = recordOf(args)
        requireIdempotency(ctx, raw)
        const input = getInput.parse(stripIdempotencyKey(raw))
        runtimeOf(ctx).service(projectIdOf(ctx, input)).deleteReport(input.report_id, 'mcp')
        return ok({ deleted: true })
      }, ctx.traceId)
  }),

  jobTool({
    name: 'report_export',
    title: '导出周报',
    description: '把周报导出为 Markdown 或 HTML 文件。返回 job_id。',
    readOnly: false,
    inputSchema: {
      project_id: projectIdSchema,
      report_id: reportIdSchema,
      dest_dir: z.string().optional().describe('目标目录（绝对路径，可省略）'),
      format: z.enum(['md', 'html']).describe('导出格式')
    },
    handler: (ctx, args) =>
      runHandler(async () => {
        const raw = recordOf(args)
        const key = requireIdempotency(ctx, raw)
        const input = exportInput.parse(stripIdempotencyKey(raw))
        const projectId = projectIdOf(ctx, input)
        const runtime = runtimeOf(ctx)
        const service = runtime.service(projectId)
        const job = await submitJob(
          ctx,
          runtime,
          'report_export',
          projectId,
          {
            readOnly: false,
            params: {
              report_id: input.report_id,
              dest_dir: input.dest_dir ?? '',
              format: input.format,
              idempotency_key: key
            }
          },
          async ({ progress }) => {
            progress(30, '渲染周报')
            const result = service.export({
              reportId: input.report_id,
              format: input.format,
              destDir: input.dest_dir,
              actor: 'mcp'
            })
            progress(100, '已导出')
            return { artifact_path: result.path, bytes: result.bytes, format: result.format }
          }
        )
        return jobQueued({ job_id: job.jobId, poll_after_ms: 1000 })
      }, ctx.traceId)
  })
]

/** Execute the approved plan through the project service as the desktop user. */
export function createReportConfirmEffect(serviceFor: (projectId: string) => WeeklyToolService): ConfirmationEffect {
  return context => {
    const projectId = context.confirmation.projectId
    if (projectId === null) throw toolError(AppErrorCode.InvalidArgument, 'Confirmation requires a project')
    const input = confirmationArgs.parse(context.args)
    const service = serviceFor(projectId)
    const current = service.getReport(input.report_id)
    if ((input.expected_updated_at !== undefined && input.expected_updated_at !== current.updatedAt) ||
        (input.expected_hash !== undefined && input.expected_hash !== current.contentHash)) {
      throw toolError(AppErrorCode.Conflict, 'Report changed after confirmation was requested')
    }
    const report = service.confirm({
      reportId: input.report_id, actor: 'user', ackFingerprints: input.ack_fingerprints,
      ackNotes: input.ack_notes, plan: input.plan
    })
    return { report: reportView(report) }
  }
}

/** Re-generate only the report revision whose replacement the user approved. */
export function createReportGenerateEffect(serviceFor: (projectId: string) => WeeklyToolService): ConfirmationEffect {
  return async context => {
    const projectId = context.confirmation.projectId
    if (projectId === null) throw toolError(AppErrorCode.InvalidArgument, 'Confirmation requires a project')
    const input = z.strictObject({
      report_id: reportIdSchema, replace: z.literal(true), skill_id: z.string().optional(),
      expected_updated_at: z.string().optional(), expected_hash: z.string().optional()
    }).parse(context.args)
    const service = serviceFor(projectId)
    const current = service.getReport(input.report_id)
    if ((input.expected_updated_at !== undefined && input.expected_updated_at !== current.updatedAt) ||
        (input.expected_hash !== undefined && input.expected_hash !== current.contentHash)) {
      throw toolError(AppErrorCode.Conflict, 'Report changed after replacement was requested')
    }
    const result = await service.generate({ reportId: input.report_id, replace: true, skillId: input.skill_id || undefined, actor: 'user' })
    return { report: reportView(result.report), violations: result.violations }
  }
}
