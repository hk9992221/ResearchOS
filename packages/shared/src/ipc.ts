import type { AppErrorShape } from './errors'
import type { AiActivity } from './types/ai'
import type { CommandChannel, CommandMap } from './contracts'
import type { PluginHostEvent, PluginPermission, PluginPromptParams, SilentUpdateInfo } from './plugin-api'
import type { IsoDateTime } from './types/common'
import type { McpStatus } from './types/mcp'

/** Envelope for every renderer → main command response. Never throw raw errors across IPC. */
export type IpcResult<T> =
  | { ok: true; data: T }
  | { ok: false; error: AppErrorShape }

export interface SenderContext {
  windowId: number
  webContentsId: number
  isMainWindow: boolean
}

/**
 * Structural validator contract. Concrete schemas come from
 * `packages/core/src/validation/*` (zod); shared stays dependency-free.
 */
export interface CommandValidator<TRequest> {
  parse(input: unknown): TRequest
}

export type CommandHandler<C extends CommandChannel> = (
  request: CommandMap[C]['req'],
  sender: SenderContext
) => CommandMap[C]['res'] | Promise<CommandMap[C]['res']>

/* --------------------------------------------------------------- events */

export type AppEvent =
  | {
      type: 'entity.changed'
      projectId: string
      entityType: string
      entityId: string
      op: 'created' | 'updated' | 'deleted' | 'restored'
    }
  | ({ type: 'ai.activity' } & AiActivity)
  | { type: 'job.progress'; jobId: string; percent: number; stage: string }
  | {
      type: 'job.done'
      jobId: string
      state: 'succeeded' | 'failed' | 'cancelled'
      error?: AppErrorShape
    }
  | { type: 'mcp.confirmations.changed' }
  | { type: 'mcp.status.changed'; status: McpStatus }
  | { type: 'plugins.changed'; marketRefreshed?: boolean }
  /** A background silent update replaced a plugin. */
  | ({ type: 'plugins.updated' } & SilentUpdateInfo)
  /** Host → mounted plugin panel event relay. */
  | { type: 'plugins.event'; pluginId: string; event: PluginHostEvent }
  /** A plugin asked for `ui.prompt` / `ui.confirm`. */
  | {
      type: 'plugins.prompt.request'
      requestId: string
      pluginId: string
      pluginName: string
      kind: 'prompt' | 'confirm'
      params: PluginPromptParams | import('./plugin-api').PluginUiConfirmParams
      permissions: PluginPermission[]
    }
  /** The pending request was withdrawn (plugin disabled or window closed). */
  | { type: 'plugins.prompt.cancel'; requestId: string }
  /** `ui.navigate` relayed to the shell router. */
  | {
      type: 'plugins.navigate'
      pluginId: string
      target: string
      projectId?: string
      entityType?: string
      entityId?: string
    }
  /** `ui.toast` relayed to the shell toast store. */
  | {
      type: 'plugins.toast'
      pluginId: string
      message: string
      level: 'info' | 'success' | 'warning' | 'error'
    }
  | { type: 'theme.system.changed'; dark: boolean }
  | { type: 'prefers.reduced-motion.changed'; reduced: boolean }
  | { type: 'app.update.progress'; percent: number }
  | { type: 'app.flush'; reason: 'close' | 'switch-workspace' | 'backup'; requestId?: string }

export type AppEventType = AppEvent['type']
export type AppEventPayload<E extends AppEventType> = Extract<AppEvent, { type: E }>

/** Compile-time assertion: instantiating it with a non-`never` type is an error. */
type AssertExhaustive<T extends never> = T

/**
 * Every event type, in one place: `scripts/tauri-build/gen-contracts.mjs`
 * generates the Rust table from this list, so the two sides cannot drift.
 */
export const APP_EVENT_TYPES = [
  'ai.activity',
  'app.flush',
  'app.update.progress',
  'entity.changed',
  'job.done',
  'job.progress',
  'mcp.confirmations.changed',
  'mcp.status.changed',
  'plugins.changed',
  'plugins.event',
  'plugins.navigate',
  'plugins.prompt.cancel',
  'plugins.prompt.request',
  'plugins.toast',
  'plugins.updated',
  'prefers.reduced-motion.changed',
  'theme.system.changed'
] as const satisfies readonly AppEventType[]

/** Fails the build when a new `AppEvent` variant is missing from `APP_EVENT_TYPES`. */
export type _AllEventTypesListed = AssertExhaustive<
  Exclude<AppEventType, (typeof APP_EVENT_TYPES)[number]>
>

export const APP_EVENT_CHANNEL_PREFIX = 'researchos:event:'

/**
 * Tauri 2 only accepts `[A-Za-z0-9\-/: _]` in event names and rejects `.`, so
 * the channel name encodes the type's dots as slashes. The payload keeps the
 * literal `type`; nothing decodes the channel back into a type.
 */
export function encodeEventType(type: AppEventType): string {
  return type.replaceAll('.', '/')
}

export function appEventChannel(type: AppEventType): string {
  return `${APP_EVENT_CHANNEL_PREFIX}${encodeEventType(type)}`
}

/* --------------------------------------------------------------- bridge */

/** Shape exposed as `window.researchos` by the Tauri bridge. */
export interface ResearchOsBridge {
  invoke<C extends CommandChannel>(
    channel: C,
    payload: CommandMap[C]['req']
  ): Promise<IpcResult<CommandMap[C]['res']>>

  /** Subscribes and returns an unsubscribe function. */
  on<E extends AppEventType>(event: E, handler: (payload: AppEventPayload<E>) => void): () => void
  off<E extends AppEventType>(event: E, handler: (payload: AppEventPayload<E>) => void): void

  readonly platform: string
  readonly versions: { electron: string; chrome: string }
}

export interface RendererReady {
  at: IsoDateTime
  locale: string
  route: string
}