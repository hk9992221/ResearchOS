/**
 * Tauri transport for the renderer-side application bridge.
 *
 * The renderer keeps talking to `window.researchos` exactly as it did under
 * Electron: `packages/desktop/src/renderer/lib/ipc.ts` only ever reads that
 * global. This module installs the same surface on top of Tauri:
 *
 *   invoke -> __TAURI_INTERNALS__.invoke('dispatch', { channel, payload? })
 *   on/off -> one Tauri event listener per channel, fanned out to subscribers
 *
 * Two properties are load bearing and must not be simplified away:
 *
 * - Window identity is never sent by the renderer. `dispatch` derives it from
 *   the WebView handle on the Rust side; this file only forwards the channel
 *   and the payload.
 * - An omitted payload and an explicit `null` are different wire values. A
 *   `void` command sends no `payload` key at all; `null` is preserved.
 *
 * `platform` and `versions` are reported from the WebView itself. There is no
 * Electron runtime, so `versions.electron` is empty instead of a fabricated
 * version string.
 */

import {
  appEventChannel,
  type AppEventPayload,
  type AppEventType,
  type CommandChannel,
  type CommandMap,
  type IpcResult,
  type ResearchOsBridge,
  type WorkspaceStatus
} from '@researchos/shared'

/** The global the renderer already reads through `lib/ipc.ts`. */
export const BRIDGE_GLOBAL_KEY = 'researchos'

/** The command Tauri exposes to A0's dispatcher. */
export const DISPATCH_COMMAND = 'dispatch'

const LISTEN_COMMAND = 'plugin:event|listen'
const UNLISTEN_COMMAND = 'plugin:event|unlisten'
/** Tauri 2 listens on every target unless a narrower one is requested. */
const EVENT_TARGET = { kind: 'Any' } as const

export interface TauriInternals {
  invoke<T = unknown>(command: string, args?: Record<string, unknown>): Promise<T>
  transformCallback(callback: (payload: unknown) => void, once?: boolean): number
}

/** `void` channels may be invoked without a payload, as under the Electron preload. */
type InvokeArgs<C extends CommandChannel> = CommandMap[C]['req'] extends void
  ? [] | [request?: CommandMap[C]['req']]
  : [request: CommandMap[C]['req']]

/** The global the renderer reads through `lib/ipc.ts`, incl. the void-argument form. */
export interface TauriBridge extends Omit<ResearchOsBridge, 'invoke'> {
  invoke<C extends CommandChannel>(
    channel: C,
    ...args: InvokeArgs<C>
  ): Promise<IpcResult<CommandMap[C]['res']>>
}

export interface BridgeOptions {
  /** Test seam; production reads `window.__TAURI_INTERNALS__`. */
  readonly internals?: TauriInternals
  readonly platform?: string
  readonly onWorkspaceChanged?: (status: WorkspaceStatus) => void
}

interface EventRegistration {
  readonly handlers: Set<(payload: unknown) => void>
  eventId: number | null
  listening: Promise<number | null> | null
  closed: boolean
  unlistened: boolean
}

/** Bridges this module installed; a WeakSet keeps re-installs idempotent. */
const installedBridges = new WeakSet<object>()

export class BridgeUnavailableError extends Error {
  constructor() {
    super('The Tauri IPC internals are unavailable. Run the renderer inside the desktop app.')
    this.name = 'BridgeUnavailableError'
  }
}

/** Reads the injected internals; the only window-typing boundary. */
export function getTauriInternals(): TauriInternals | null {
  const scope = globalThis as { __TAURI_INTERNALS__?: TauriInternals }
  return scope.__TAURI_INTERNALS__ ?? null
}

function isInstalledBridge(value: unknown): value is TauriBridge {
  return typeof value === 'object' && value !== null && installedBridges.has(value)
}

/** installBridge exposes `window.researchos` once per document. */
export function installBridge(options: BridgeOptions = {}): TauriBridge {
  const scope = globalThis as Record<string | symbol, unknown>
  const existing = scope[BRIDGE_GLOBAL_KEY]
  if (isInstalledBridge(existing)) return existing

  const internals = options.internals ?? getTauriInternals()
  if (internals === null) throw new BridgeUnavailableError()

  const bridge = createBridge(internals, options)
  installedBridges.add(bridge)
  scope[BRIDGE_GLOBAL_KEY] = bridge
  return bridge
}

function createBridge(internals: TauriInternals, options: BridgeOptions): TauriBridge {
  // One Tauri listener per event channel. Every `on` for the same channel joins
  // this registration, so a remount (React StrictMode, HMR) cannot turn one
  // broadcast into several deliveries.
  const channels = new Map<string, EventRegistration>()

  function deliver(registration: EventRegistration, raw: unknown): void {
    if (registration.closed) return
    const payload =
      raw !== null && typeof raw === 'object' && 'payload' in raw ? raw.payload : raw
    // Snapshot: a handler may unsubscribe itself or another handler.
    for (const handler of [...registration.handlers]) handler(payload)
  }

  function startListening(channel: string, registration: EventRegistration): void {
    const callbackId = internals.transformCallback((raw) => deliver(registration, raw))
    registration.listening = internals
      .invoke<number>(LISTEN_COMMAND, { event: channel, target: EVENT_TARGET, handler: callbackId })
      .then((eventId) => {
        registration.eventId = typeof eventId === 'number' ? eventId : null
        return registration.eventId
      })
      .catch(() => null)
  }

  function stopListening(channel: string, registration: EventRegistration): void {
    registration.closed = true
    channels.delete(channel)
    const listening = registration.listening
    if (listening === null) return
    // The listen call may still be in flight: unsubscribe only after it
    // resolves, otherwise the Tauri side keeps a listener nobody can remove.
    void listening.then(async (eventId) => {
      if (eventId === null || registration.unlistened) return
      registration.unlistened = true
      try {
        await internals.invoke(UNLISTEN_COMMAND, {
          event: channel,
          eventId,
          target: EVENT_TARGET
        })
      } catch {
        // The document is going away; Rust drops the listeners with it.
      }
    })
  }

  async function invoke<C extends CommandChannel>(
    channel: C,
    ...args: InvokeArgs<C>
  ): Promise<IpcResult<CommandMap[C]['res']>> {
    const request = args[0] as CommandMap[C]['req'] | undefined
    const outgoing: Record<string, unknown> = { channel }
    // `undefined` here means "this command takes no payload". Writing the key
    // would make Rust see an explicit null instead.
    if (request !== undefined) outgoing['payload'] = request
    const result = await internals.invoke<IpcResult<CommandMap[C]['res']>>(DISPATCH_COMMAND, outgoing)
    if (result.ok && (channel === 'workspace.open' || channel === 'workspace.close')) {
      // Programmatic callers bypass the wizard and its query invalidations.
      options.onWorkspaceChanged?.(result.data as WorkspaceStatus)
    }
    return result
  }

  function on<E extends AppEventType>(
    event: E,
    handler: (payload: AppEventPayload<E>) => void
  ): () => void {
    const channel = appEventChannel(event)
    let registration = channels.get(channel)
    if (registration === undefined) {
      registration = {
        handlers: new Set(),
        eventId: null,
        listening: null,
        closed: false,
        unlistened: false
      }
      channels.set(channel, registration)
      startListening(channel, registration)
    }
    const listener = handler as (payload: unknown) => void
    const active = registration
    active.handlers.add(listener)

    let detached = false
    return () => {
      if (detached) return
      detached = true
      active.handlers.delete(listener)
      if (active.handlers.size === 0) stopListening(channel, active)
    }
  }

  function off<E extends AppEventType>(
    event: E,
    handler: (payload: AppEventPayload<E>) => void
  ): void {
    const channel = appEventChannel(event)
    const registration = channels.get(channel)
    if (registration === undefined) return
    registration.handlers.delete(handler as (payload: unknown) => void)
    if (registration.handlers.size === 0) stopListening(channel, registration)
  }

  return {
    invoke,
    on,
    off,
    platform: options.platform ?? detectPlatform(),
    versions: { electron: '', chrome: detectWebViewVersion() }
  }
}

/** Maps the WebView user agent onto the `process.platform` names the UI uses. */
function detectPlatform(): string {
  const agent = typeof navigator === 'undefined' ? '' : navigator.userAgent
  if (/Windows/iu.test(agent)) return 'win32'
  if (/Mac OS X|Macintosh/iu.test(agent)) return 'darwin'
  if (/Android/iu.test(agent)) return 'android'
  if (/Linux|X11/iu.test(agent)) return 'linux'
  return 'unknown'
}

/** WebView2/WebKitGTK report their Chromium version in the Chrome token. */
function detectWebViewVersion(): string {
  const agent = typeof navigator === 'undefined' ? '' : navigator.userAgent
  return /Chrome\/([\d.]+)/u.exec(agent)?.[1] ?? ''
}
