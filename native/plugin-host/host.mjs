// The ResearchOS plugin script host.
//
// One process per enabled plugin, spawned on demand by the Rust
// `PluginHost` and terminated on disable or app exit. Frames are
// newline-delimited JSON on stdin/stdout; stdout carries protocol frames only,
// so a plugin's console output can never corrupt the channel.
//
// Plugin code runs in a `vm` context that exposes exactly `{ console,
// researchos }` — no `require`, `module`, `exports`, `process`, `global` or
// `Buffer` — mirroring `packages/desktop/src/main/plugins/bootstrap.ts`.
//
// This is a temporary compatibility layer for P1 (28 §1): it makes the Node
// requirement explicit and measurable. The distribution, startup, residency
// and exit costs are recorded in docs/tauri/runs/r01/A5/report.md.

import { readFileSync, statSync } from 'node:fs'
import * as readline from 'node:readline'
import * as vm from 'node:vm'

const MAX_MAIN_BYTES = 5 * 1024 * 1024
const MAIN_EXECUTION_TIMEOUT_MS = 5_000
const RPC_TIMEOUT_MS = 15_000

const out = process.stdout
function send(frame) {
  out.write(JSON.stringify(frame) + '\n')
}

function formatArgs(args) {
  return args
    .map((value) => {
      if (typeof value === 'string') return value
      if (value instanceof Error) return value.stack ?? value.message
      try {
        return JSON.stringify(value)
      } catch {
        return String(value)
      }
    })
    .join(' ')
}

function deepFreeze(value) {
  if (typeof value !== 'object' || value === null || Object.isFrozen(value)) return value
  Object.freeze(value)
  for (const child of Object.values(value)) deepFreeze(child)
  return value
}

const listeners = new Set()
const pending = new Map()
let sequence = 0
let shuttingDown = false
let pluginId = ''
let started = false

function request(method, params) {
  return new Promise((resolve, reject) => {
    if (shuttingDown) {
      reject(new Error('plugin host is shutting down'))
      return
    }
    sequence += 1
    const requestId = 'script-' + sequence
    const timer = setTimeout(() => {
      pending.delete(requestId)
      reject(new Error('plugin RPC timed out: ' + method))
    }, RPC_TIMEOUT_MS)
    pending.set(requestId, { resolve, reject, timer })
    send({ type: 'request', requestId, method, params: params ?? {} })
  })
}

function log(level, message) {
  send({ type: 'log', level, message })
}

function shutdown(code) {
  if (shuttingDown) {
    process.exit(code)
  }
  shuttingDown = true
  for (const entry of pending.values()) {
    clearTimeout(entry.timer)
    entry.reject(new Error('plugin host is shutting down'))
  }
  pending.clear()
  // Give the frame a chance to flush before leaving.
  out.write('', () => process.exit(code))
  setTimeout(() => process.exit(code), 100).unref()
}

function storageNamespace() {
  const scope = (options) =>
    options !== undefined && options.projectId !== undefined ? { projectId: options.projectId } : {}
  return {
    async get(key, options) {
      const result = await request('storage.get', { key, ...scope(options) })
      return result.found ? result.value : undefined
    },
    async set(key, value, options) {
      if (value === undefined) {
        throw new TypeError(
          'researchos.storage.set requires a value; use researchos.storage.delete(key) to remove a key'
        )
      }
      await request('storage.set', { key, value, ...scope(options) })
    },
    async delete(key, options) {
      const result = await request('storage.delete', { key, ...scope(options) })
      return result.deleted
    },
    async list(options) {
      return request('storage.list', options ?? {})
    },
    async clear(options) {
      const result = await request('storage.clear', scope(options))
      return result.deletedCount
    }
  }
}

function start(init) {
  pluginId = init.pluginId
  const info = statSync(init.mainPath)
  if (!info.isFile()) throw new Error('plugin main is not a file: ' + init.mainPath)
  if (info.size > MAX_MAIN_BYTES) throw new Error('plugin main exceeds ' + MAX_MAIN_BYTES + ' bytes')
  const source = readFileSync(init.mainPath, 'utf8')
  const consoleObject = {
    log: (...args) => log('log', formatArgs(args)),
    info: (...args) => log('info', formatArgs(args)),
    warn: (...args) => log('warn', formatArgs(args)),
    error: (...args) => log('error', formatArgs(args)),
    debug: (...args) => log('debug', formatArgs(args))
  }
  const researchos = deepFreeze({
    pluginId: init.pluginId,
    version: init.version,
    apiVersion: init.apiVersion,
    storage: storageNamespace(),
    pluginBridge: deepFreeze({
      request(method, params) {
        if (typeof method !== 'string' || method === '') {
          throw new TypeError('request method must be a non-empty string')
        }
        return request(method, params)
      },
      onEvent(handler) {
        if (typeof handler !== 'function') throw new TypeError('onEvent requires a function')
        listeners.add(handler)
        return () => listeners.delete(handler)
      },
      resize(width, height) {
        if (!Number.isFinite(width) || !Number.isFinite(height)) {
          throw new TypeError('resize requires finite numbers')
        }
        send({ type: 'resize', width, height })
      }
    })
  })
  // The vm context starts without Node globals; the explicit deletions keep a
  // future host change from widening this plugin's surface.
  const sandbox = { console: Object.freeze(consoleObject), researchos }
  for (const key of ['require', 'module', 'exports', 'process', 'global', 'Buffer']) {
    delete sandbox[key]
  }
  const context = vm.createContext(sandbox, { name: 'plugin:' + init.pluginId })
  vm.runInContext(source, context, {
    filename: init.mainPath,
    timeout: MAIN_EXECUTION_TIMEOUT_MS,
    displayErrors: true
  })
  started = true
  send({ type: 'ready', pluginId: init.pluginId })
}

function dispatch(message) {
  const type = message && message.type
  if (type === 'response') {
    const entry = pending.get(message.requestId)
    if (entry === undefined) return
    pending.delete(message.requestId)
    clearTimeout(entry.timer)
    if (message.ok) entry.resolve(message.result)
    else {
      const error = new Error(
        message.error && typeof message.error.message === 'string'
          ? message.error.message
          : 'plugin RPC failed'
      )
      error.code = message.error && message.error.code
      error.details = message.error && message.error.details
      entry.reject(error)
    }
    return
  }
  if (type === 'event') {
    const event = message.event
    if (!event || typeof event.type !== 'string') return
    for (const listener of listeners) {
      try {
        listener(event)
      } catch (error) {
        log('error', 'plugin event listener failed: ' + formatArgs([error]))
      }
    }
  }
}

// A parent that disappears must not leave this process behind.
const initialParent = process.ppid
setInterval(() => {
  if (process.ppid !== initialParent) {
    process.exit(0)
  }
}, 1000).unref()

const input = readline.createInterface({ input: process.stdin, crlfDelay: Infinity })
input.on('line', (line) => {
  if (line.trim() === '') return
  let frame
  try {
    frame = JSON.parse(line)
  } catch (error) {
    log('error', 'invalid host frame: ' + formatArgs([error]))
    return
  }
  const op = frame && frame.op
  try {
    if (op === 'init') {
      if (started) throw new Error('plugin host is already initialized')
      start(frame)
      return
    }
    if (op === 'event') {
      dispatch({ type: 'event', event: frame.event })
      return
    }
    if (op === 'shutdown') {
      shutdown(0)
      return
    }
    if (op === 'response') {
      dispatch(frame)
      return
    }
    log('warn', 'unknown host op: ' + String(op))
  } catch (error) {
    send({
      type: 'error',
      error: error instanceof Error ? error.message : String(error)
    })
    shutdown(1)
  }
})
// stdin EOF means the host dropped us: exit instead of lingering.
input.on('close', () => shutdown(0))

process.on('SIGTERM', () => shutdown(0))
process.on('SIGINT', () => shutdown(0))
process.on('SIGHUP', () => shutdown(0))
process.on('uncaughtException', (error) => {
  send({ type: 'error', error: formatArgs([error]) })
  shutdown(1)
})
process.on('unhandledRejection', (reason) => {
  send({ type: 'error', error: formatArgs([reason]) })
  shutdown(1)
})
