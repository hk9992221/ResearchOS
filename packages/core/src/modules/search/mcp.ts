import { z } from 'zod'
import { setTimeout as delay } from 'node:timers/promises'

import { AppErrorCode, searchConditions } from '@researchos/shared'
import { searchFiltersSchema, searchStrategy, savedSearchQuerySchema } from '../../validation/search'
import type { Confirmations } from '../mcp/confirmations'
import type { ConfirmationEffect } from '../mcp/executors'
import { argsHash } from '../mcp/idempotency'
import { searchPreferences, updateSearchPreferences } from './preferences'

import type { SearchEngine } from './engine'
import type { Scope, SearchHit, SearchRequest } from './types'
import { confirmTool, fail, jobQueued, jobTool, ok, pending, readTool, runHandler, toolError, writeTool } from '../mcp/tools'
import type { HandlerContext, ProgressReporter, ToolDefinition } from '../mcp/types'

/**
 * The three search tools, exactly as listed in
 * `docs/mcp-tools-catalog.json` (classes R, R, J; the reindex job is read-only
 * and needs no idempotency key). The composition root binds the engine through
 * the services bag under `SEARCH_RUNTIME_KEY`.
 */

export const SEARCH_RUNTIME_KEY = 'search.runtime'

export interface SearchJobRequest {
  tool: string
  projectId: string
  clientId: string
  readOnly: boolean
  params: Record<string, unknown>
  traceId: string
  signal: AbortSignal
  run: (context: { signal: AbortSignal; progress: ProgressReporter }) => Promise<unknown>
}

export interface SearchJobPort {
  submit(request: SearchJobRequest): Promise<{ jobId: string }>
}

export interface SearchMcpRuntime {
  engine: SearchEngine
  jobs?: SearchJobPort
  confirmationQueued?: () => void
}

function runtimeOf(ctx: HandlerContext): SearchMcpRuntime {
  const runtime = ctx.services[SEARCH_RUNTIME_KEY]
  if (runtime === undefined) {
    throw toolError(AppErrorCode.Internal, 'search runtime is not wired', { traceId: ctx.traceId })
  }
  return runtime as SearchMcpRuntime
}

function scopeOf(ctx: HandlerContext, args: { scope: 'project' | 'global'; project_id?: string }): Scope {
  if (args.scope === 'global') {
    if (args.project_id !== undefined) {
      throw toolError(AppErrorCode.InvalidArgument, 'global scope does not accept project_id', {
        field: 'project_id'
      })
    }
    return { kind: 'global' }
  }
  const projectId = args.project_id
  if (projectId === undefined || projectId === '') {
    throw toolError(AppErrorCode.InvalidArgument, 'project scope requires project_id', {
      field: 'project_id'
    })
  }
  if (ctx.projectId !== null && ctx.projectId !== projectId) {
    throw toolError(AppErrorCode.InvalidArgument, 'project_id does not match the request context', {
      field: 'project_id'
    })
  }
  return { kind: 'project', projectId }
}

function hitView(hit: SearchHit): Record<string, unknown> {
  return {
    doc_id: hit.docId,
    kind: hit.entityType,
    source: hit.source,
    entity_id: hit.entityId,
    project_id: hit.projectId === '' ? null : hit.projectId,
    title: hit.title,
    project_name: hit.projectName,
    archived: hit.archived,
    deleted: hit.deleted,
    updated_at: hit.updatedAt,
    snippets: hit.snippets,
    locator: hit.locator,
    snippet: hit.snippets[0]?.text ?? '',
    page_no: hit.locator.pageNo ?? null,
    block_no: hit.locator.blockNo ?? null,
    heading: hit.locator.heading ?? null,
    rects: hit.locator.rects ?? [],
    score: hit.score,
    target: {
      kind: hit.target.kind,
      project_id: hit.target.projectId === '' ? null : hit.target.projectId,
      entity_id: hit.target.entityId,
      paper_id: hit.target.paperId === '' ? null : hit.target.paperId,
      pdf_path: hit.target.pdfPath === '' ? null : hit.target.pdfPath,
      page_no: hit.target.locator.pageNo ?? null,
      locator: hit.target.locator,
      source: hit.target.source
    }
  }
}

const scopeArg = z.enum(['project', 'global']).describe('检索作用域（project 时必须给 project_id）')
const projectIdArg = z.string().min(1).max(64).optional().describe('项目 ID')
const entityKindArg = z.enum(['paper', 'note', 'db_record', 'idea', 'experiment'])

const searchShape = {
  query: z.string().max(2048).describe('检索词'),
  parse_conditions: z.boolean().optional().describe('解析 type:、year:、updated: 前缀，默认 true'),
  scope: scopeArg,
  project_id: projectIdArg,
  kinds: z.array(entityKindArg).max(8).describe('实体类型过滤').optional(),
  sources: searchFiltersSchema.shape.sources,
  year_min: searchFiltersSchema.shape.yearMin,
  year_max: searchFiltersSchema.shape.yearMax,
  authors: searchFiltersSchema.shape.authors,
  paper_ids: searchFiltersSchema.shape.paperIds,
  updated_after: searchFiltersSchema.shape.updatedAfter,
  limit: z.number().int().min(1).max(100).describe('返回条数，默认 20，上限 100').optional(),
  offset: z.number().int().min(0).describe('偏移量，默认 0').optional(),
  strategy: z.enum(['keyword', 'hybrid', 'decision', 'rerank', 'rerank_decision']).optional(),
  rerank: z.union([z.enum(['auto','off','force']),z.boolean()]).optional().describe('默认 auto；force 仅在工作区已授权重排时可用'),
  include_deleted: z.boolean().describe('是否包含已删除文档，默认 false').optional()
}

const statusShape = {
  scope: scopeArg,
  project_id: projectIdArg,
  job_id: z.string().min(1).max(64).optional().describe('精确索引作业 ID，可查询早于最近十条的作业')
}

const reindexShape = {
  scope: scopeArg,
  project_id: projectIdArg,
  reparse_pdf: z.boolean().describe('是否重新解析 PDF，默认 false').optional(),
  rebuild_vector: z.boolean().describe('是否重建向量，默认 false').optional()
}

const searchTool = readTool({
  name: 'search',
  title: '检索',
  description:
    '检索项目或全局文献索引（关键词与向量融合；rerank 不可用时降级为融合排序）。scope=global 时归档项目默认参与；kinds 用实体类型过滤；只读，不记 Activity。',
  inputSchema: searchShape,
  handler: async (ctx, args) => {
    try {
      const runtime = runtimeOf(ctx)
      const scope = scopeOf(ctx, args)
      const parsed = args.parse_conditions === false ? {query: args.query, filters: {}, tokens: []} : searchConditions(args.query, runtime.engine.now().getTime())
      const filters = {
        ...parsed.filters,
        ...(args.kinds === undefined ? {} : { entityTypes: args.kinds }),
        ...(args.sources === undefined ? {} : { sources: args.sources }),
        ...(args.year_min === undefined ? {} : { yearMin: args.year_min }),
        ...(args.year_max === undefined ? {} : { yearMax: args.year_max }),
        ...(args.authors === undefined ? {} : { authors: args.authors }),
        ...(args.paper_ids === undefined ? {} : { paperIds: args.paper_ids }),
        ...(args.updated_after === undefined ? {} : { updatedAfter: args.updated_after })
      }
      if (filters.yearMin !== undefined && filters.yearMax !== undefined && filters.yearMin > filters.yearMax) {
        throw toolError(AppErrorCode.InvalidArgument, 'year_min must be <= year_max')
      }
      const configured = runtime.engine.strategy()
      const requested = args.strategy ?? configured
      const mode = typeof args.rerank === 'string' ? args.rerank : args.rerank === false ? 'off' : 'auto'
      const allowsDecision = configured === 'decision' || configured === 'rerank_decision'
      const allowsRerank = configured === 'rerank' || configured === 'rerank_decision'
      const decision = allowsDecision && (requested === 'decision' || requested === 'rerank_decision')
      const dedicated = allowsRerank && (requested === 'rerank' || requested === 'rerank_decision' || mode === 'force')
      const strategy = configured === 'keyword' || requested === 'keyword' ? 'keyword'
        : decision && dedicated ? 'rerank_decision' : decision ? 'decision' : dedicated ? 'rerank' : 'hybrid'
      const request: SearchRequest = {
        query: parsed.query,
        scope,
        filters,
        limit: args.limit,
        offset: args.offset,
        includeDeleted: args.include_deleted,
        rerank: mode === 'force' && !allowsRerank ? 'auto' : mode,
        strategy
      }
      const response = await runtime.engine.query(request)
      const warning = response.degraded.some(
        (reason) => reason === 'rerank_unavailable' || reason === 'rerank_timeout'
      )
        ? { code: 'RERANK_UNAVAILABLE' }
        : undefined
      return ok({
        hits: response.hits.map(hitView),
        took_ms: response.tookMs,
        timings: response.timings,
        configured_strategy: configured,
        effective_strategy: strategy,
        effective_rerank: request.rerank,
        parsed_query: parsed.query,
        parsed_conditions: parsed.tokens,
        filters,
        total: response.total,
        has_more: response.hasMore,
        partial: response.partial,
        degraded: response.degraded,
        ...(warning === undefined ? {} : { warning }),
        index_epoch: response.indexEpoch
      })
    } catch (error) {
      return fail(error, ctx.traceId)
    }
  }
})

const statusTool = readTool({
  name: 'search_index_status',
  title: '索引状态',
  description: '返回项目或全局文献索引的健康度、进度与最近错误（只读）。',
  inputSchema: statusShape,
  handler: async (ctx, args) => {
    try {
      const runtime = runtimeOf(ctx)
      const scope = scopeOf(ctx, args)
      const status = await runtime.engine.status(scope)
      const jobs = args.job_id === undefined ? status.jobs : runtime.engine.jobs(runtime.engine.scopeContext(scope),1,args.job_id)
      if (args.job_id && !jobs.length) throw toolError(AppErrorCode.NotFound,'索引作业不存在')
      const activeJobs = status.jobs.filter((job) => job.state === 'pending' || job.state === 'running')
      const state = status.indexing
        ? 'indexing'
        : status.failed > 0 || status.lastError !== null
          ? 'degraded'
          : 'ready'
      return ok({
        scope: scope.kind,
        project_id: scope.kind === 'project' ? (scope.projectId ?? '') : null,
        state,
        progress: status.progress,
        doc_counts: { docs: status.docs, chunks: status.chunks, dirty: status.dirty, failed: status.failed },
        vector_available: runtime.engine.vectorAvailable,
        fts5_available: runtime.engine.fts5TrigramAvailable,
        last_indexed_at: status.lastIndexedAt,
        last_error: status.lastError === null ? null : '索引处理发生错误',
        stale: status.stale,
        schema_version: status.schemaVersion,
        parser_version: status.parserVersion,
        embedding_model: status.embeddingModel,
        rerank_status: runtime.engine.rerankStatus(),
        jobs: jobs.map(job => ({job_id:job.jobId, state:job.state, scope_kind:job.scopeKind, project_id:job.scopeId || null, total:job.total, processed:job.processed, failed:job.failed, cancel_requested:job.cancelRequested, created_at:job.createdAt, started_at:job.startedAt, finished_at:job.finishedAt, last_error:job.lastError === null ? null : '索引处理发生错误'})),
        active_jobs: activeJobs.map((job) => ({
          job_id: job.jobId,
          scope_kind: job.scopeKind,
          state: job.state,
          total: job.total,
          processed: job.processed,
          failed: job.failed,
          cancel_requested: job.cancelRequested
        }))
      })
    } catch (error) {
      return fail(error, ctx.traceId)
    }
  }
})

const reindexTool = jobTool({
  name: 'search_reindex',
  title: '重建索引',
  description:
    '提交索引重建作业并等待内部索引结果。只读作业，不改变科研数据。使用 job get 查看进度或 job cancel 取消；结果中的 job_id 是索引作业 ID。',
  readOnly: true,
  inputSchema: reindexShape,
  handler: async (ctx, args) => {
    try {
      const runtime = runtimeOf(ctx)
      const scope = scopeOf(ctx, args)
      const params = {
        scope: scope.kind,
        project_id: scope.projectId ?? null,
        reparse_pdf: args.reparse_pdf === true,
        rebuild_vector: args.rebuild_vector === true
      }
      const run = async (): Promise<Record<string, unknown>> => {
        const indexJobId = await runtime.engine.reindex({
          scope,
          reparsePdf: args.reparse_pdf,
          rebuildVector: args.rebuild_vector
        })
        return { job_id: indexJobId, scope: scope.kind, project_id: scope.projectId ?? null }
      }
      if (runtime.jobs !== undefined) {
        const job = await runtime.jobs.submit({
          tool: 'search_reindex',
          projectId: scope.projectId ?? '',
          clientId: ctx.principal.clientId,
          readOnly: true,
          params,
          traceId: ctx.traceId,
          signal: ctx.signal,
          run: async ({signal,progress}) => {
            signal.throwIfAborted()
            const result = await run()
            const jobId = result.job_id as string
            const cancel = () => { void runtime.engine.cancelJob(jobId,scope).catch(()=>{}) }
            signal.addEventListener('abort',cancel,{once:true})
            try {
              if (signal.aborted) cancel()
              for (;;) {
                signal.throwIfAborted()
                const indexJob = runtime.engine.jobs(runtime.engine.scopeContext(scope),1,jobId)[0]
                if (!indexJob) throw toolError(AppErrorCode.NotFound,'索引作业不存在')
                const state = indexJob.state
                if (state === 'done' || state === 'canceled' || state === 'failed') {
                  return {...result, state, processed:indexJob.processed, failed:indexJob.failed, last_error:indexJob.lastError === null ? null : '索引处理发生错误'}
                }
                progress(indexJob.total ? 100*indexJob.processed/indexJob.total : 0,'索引作业 '+jobId)
                await delay(200,undefined,{signal})
              }
            } finally { signal.removeEventListener('abort',cancel) }
          }
        })
        return jobQueued({ job_id: job.jobId, poll_after_ms: 1000 })
      }
      // No MCP job manager in this process: the index job id is the pollable
      // handle and `search_index_status` reports its progress.
      const result = await run()
      return jobQueued({ job_id: result.job_id, poll_after_ms: 1000 })
    } catch (error) {
      return fail(error, ctx.traceId)
    }
  }
})


const cancelTool = writeTool({
  name: 'search_index_cancel',
  title: '取消索引作业',
  description: '按作用域取消索引重建作业。使用 index-status 返回的索引 job_id。',
  inputSchema: { ...statusShape, job_id: z.string().min(1).max(64) },
  handler: (ctx, args) => runHandler(async () => {
    const engine = runtimeOf(ctx).engine
    await engine.cancelJob(args.job_id, scopeOf(ctx, args))
    return ok({ job_id: args.job_id, cancel_requested: true })
  }, ctx.traceId)
})

const policyGet = readTool({
  name:'search_policy_get', title:'检索模型策略',
  description:'查看工作区当前授权的检索策略和能力状态。',
  inputSchema:{},
  handler: (ctx) => runHandler(() => {
    const engine = runtimeOf(ctx).engine
    return ok({strategy:engine.strategy(), vector_available:engine.vectorAvailable, rerank_status:engine.rerankStatus()})
  },ctx.traceId)
})

const policySet = confirmTool({
  name:'search_policy_set', title:'确认检索模型策略',
  description:'请求桌面确认改变工作区策略。除 keyword 外，允许向配置的模型发送检索词、索引及候选文档文本。',
  inputSchema:{strategy:searchStrategy},
  handler:(ctx,input) => runHandler(() => {
    const runtime=runtimeOf(ctx)
    const args={strategy:input.strategy,expected_strategy:runtime.engine.strategy()}
    const confirmations=ctx.services['confirmations'] as Confirmations
    const impact={ previous_strategy:args.expected_strategy, strategy:args.strategy, external_model:args.strategy!=='keyword' }
    const title='更改工作区搜索模型策略'
    const confirmation=confirmations.enqueue(ctx.principal,{tool:'search_policy_set',args,argsHash:argsHash(args),title,summary:'从 '+args.expected_strategy+' 改为 '+args.strategy+'。非关键词策略允许向配置的模型发送检索词与文档文本。',impact,traceId:ctx.traceId})
    runtime.confirmationQueued?.()
    return pending({confirmation_id:confirmation.id,expires_at:confirmation.expiresAt,title,impact})
  },ctx.traceId)
})

export function createSearchPolicyEffect(engineFor: () => SearchEngine): ConfirmationEffect {
  return ({args}) => {
    const input = z.strictObject({strategy:searchStrategy,expected_strategy:searchStrategy}).parse(args)
    const engine=engineFor()
    if (engine.strategy() !== input.expected_strategy) throw toolError(AppErrorCode.Conflict,'搜索策略已变化，请重新申请确认')
    engine.setStrategy(input.strategy)
    return {strategy:engine.strategy()}
  }
}

const preferencesGet = readTool({
  name:'search_preferences_get', title:'搜索收藏及历史',
  description:'读取工作区已收藏搜索、历史记录和历史记录授权开关。',inputSchema:{},
  handler:ctx => runHandler(()=>ok({...searchPreferences(runtimeOf(ctx).engine)}),ctx.traceId)
})
const preferencesUpdate = writeTool({
  name:'search_preferences_update', title:'修改搜索收藏及历史',
  description:'收藏查询、记录已授权历史、开启/关闭历史或清除集合。历史默认关闭；查询不会自动记录。',
  inputSchema:{
    action:z.enum(['save','remember','clear_saved','clear_history','history_enabled']),
    entry:savedSearchQuerySchema.optional(),
    enabled:z.boolean().optional()
  },
  handler:(ctx,args)=>runHandler(()=>{
    const engine=runtimeOf(ctx).engine
    const action=args.action
    if (action==='save'||action==='remember') {
      if (!args.entry || args.enabled!==undefined) throw toolError(AppErrorCode.InvalidArgument,'entry 必须提供')
      return ok({...updateSearchPreferences(engine,{action,entry:args.entry})})
    }
    if (action==='history_enabled') {
      if (args.enabled===undefined || args.entry!==undefined) throw toolError(AppErrorCode.InvalidArgument,'enabled 必须提供')
      return ok({...updateSearchPreferences(engine,{action,enabled:args.enabled})})
    }
    if (args.enabled!==undefined || args.entry!==undefined) throw toolError(AppErrorCode.InvalidArgument,'清除操作不接受其他参数')
    return ok({...updateSearchPreferences(engine,{action})})
  },ctx.traceId)
})

export const searchTools: readonly ToolDefinition[] = [searchTool, statusTool, reindexTool, cancelTool, policyGet, policySet, preferencesGet, preferencesUpdate]
