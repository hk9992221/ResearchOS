import { contextBridge, ipcRenderer, type IpcRendererEvent } from 'electron'

import {
  APP_EVENT_CHANNEL_PREFIX,
  type AppEventPayload,
  type AppEventType,
  type CommandChannel,
  type CommandMap,
  type IpcResult,
  type ResearchOsBridge
} from '@researchos/shared'

interface Subscription {
  channel: string
  handler: unknown
  listener: (event: IpcRendererEvent, payload: unknown) => void
}

const subscriptions: Subscription[] = []

function removeSubscription(entry: Subscription): void {
  const index = subscriptions.indexOf(entry)
  if (index === -1) return
  subscriptions.splice(index, 1)
  ipcRenderer.removeListener(entry.channel, entry.listener)
}

const bridge: ResearchOsBridge = {
  invoke<C extends CommandChannel>(
    channel: C,
    payload: CommandMap[C]['req']
  ): Promise<IpcResult<CommandMap[C]['res']>> {
    return ipcRenderer.invoke(channel, payload)
  },

  on<E extends AppEventType>(event: E, handler: (payload: AppEventPayload<E>) => void): () => void {
    const channel = `${APP_EVENT_CHANNEL_PREFIX}${event}`
    const listener = (_event: IpcRendererEvent, payload: unknown): void => {
      // Payloads are produced by this app's main process for this event type.
      handler(payload as AppEventPayload<E>)
    }
    const entry: Subscription = { channel, handler, listener }
    subscriptions.push(entry)
    ipcRenderer.on(channel, listener)
    return () => removeSubscription(entry)
  },

  off<E extends AppEventType>(event: E, handler: (payload: AppEventPayload<E>) => void): void {
    const channel = `${APP_EVENT_CHANNEL_PREFIX}${event}`
    const entry = subscriptions.find((item) => item.channel === channel && item.handler === handler)
    if (entry !== undefined) removeSubscription(entry)
  },

  platform: process.platform,
  versions: {
    electron: process.versions.electron,
    chrome: process.versions.chrome
  }
}

contextBridge.exposeInMainWorld('researchos', bridge)

// The channel is private to the desktop process. Never accept a storage key,
// arbitrary URL or executable code from a client.
ipcRenderer.on('dashboard.local', (event, payload: {
  root: string
  request: import('@researchos/core/modules/dashboard/mcp').DesktopRequest
}) => {
  const port = event.ports[0]
  if (!port) return
  try {
    const { root, request } = payload
    const pinnedKey = 'researchos.home.pinned:' + root
    const captureKey = 'researchos.home.capture:' + root
    const read = (key: string): unknown => {
      try { return JSON.parse(localStorage.getItem(key) ?? '[]') }
      catch { return [] }
    }
    if (request.op === 'update') {
      const { pinned, capture } = request.changes
      if (pinned) {
        localStorage.setItem(pinnedKey, JSON.stringify(pinned))
        window.dispatchEvent(new StorageEvent('storage', { key: pinnedKey }))
      }
      if (capture === null) localStorage.removeItem(captureKey)
      else if (capture) localStorage.setItem(captureKey, capture)
    } else if (request.op === 'open') {
      if (!request.path.startsWith('/p/')) throw Error('Invalid material')
      window.location.hash = request.path
    }
    port.postMessage({
      pinned: read(pinnedKey), capture: localStorage.getItem(captureKey),
      recent: read('researchos.recent-work.v1:' + root),
      positions: request.op === 'read' && request.projectId
        ? read('researchos.positions.v1:' + JSON.stringify([root, request.projectId])) : []
    })
  } catch { port.postMessage(null) }
  finally { port.close() }
})