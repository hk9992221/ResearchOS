import { appError, AppErrorCode } from '../../errors'
import { Confirmations } from '../mcp/confirmations'
import type { HandlerContext, ProgressReporter } from '../mcp/types'
import type { LiteratureModule } from './module'

export const LITERATURE_RUNTIME_KEY = 'literature.runtime'

export interface LiteratureJobRequest {
  tool: string
  projectId: string | null
  clientId: string
  readOnly: boolean
  params: Record<string, unknown>
  traceId: string
  signal: AbortSignal
  run: (context: { signal: AbortSignal; progress: ProgressReporter }) => Promise<unknown>
}

export interface LiteratureJobPort {
  submit(request: LiteratureJobRequest): Promise<{ jobId: string }>
}

export interface LiteratureMcpRuntime {
  service(): LiteratureModule
  jobs: LiteratureJobPort
  pickFolder?: (title: string) => Promise<string | null>
  saveBibTeX?: (content: string) => Promise<boolean>
  changed?: (projectId: string, folderId?: string) => void
  confirmationQueued?: () => void
}

export function runtimeOf(ctx: HandlerContext): LiteratureMcpRuntime {
  const value = ctx.services[LITERATURE_RUNTIME_KEY]
  if (value === undefined) {
    throw appError(AppErrorCode.Internal, 'literature runtime is not wired', {
      details: { traceId: ctx.traceId }
    })
  }
  // The composition root installs exactly this shape; the bag is string-keyed.
  const runtime: LiteratureMcpRuntime = value as LiteratureMcpRuntime
  return runtime
}

export function serviceOf(ctx: HandlerContext): LiteratureModule {
  return runtimeOf(ctx).service()
}

export async function submitJob(
  ctx: HandlerContext,
  runtime: LiteratureMcpRuntime,
  tool: string,
  projectId: string | null,
  readOnly: boolean,
  params: Record<string, unknown>,
  run: (context: { signal: AbortSignal; progress: ProgressReporter }) => Promise<unknown>
): Promise<{ jobId: string }> {
  return runtime.jobs.submit({
    tool,
    projectId,
    clientId: ctx.principal.clientId,
    readOnly,
    params,
    traceId: ctx.traceId,
    signal: ctx.signal,
    run
  })
}

export function confirmationsOf(ctx: HandlerContext): Confirmations {
  const value = ctx.services['confirmations']
  if (!(value instanceof Confirmations)) {
    throw appError(AppErrorCode.Internal, 'confirmation service is not wired', {
      details: { traceId: ctx.traceId }
    })
  }
  return value
}
