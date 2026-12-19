//! Renderer half of the in-process `DashboardPort` (A0, m00692).
//!
//! Electron's preload answered `dashboard.local` from the renderer's own
//! localStorage. Tauri keeps that storage and those keys untouched; Rust emits
//! `researchos:dashboard:request` and this responder answers on
//! `researchos:dashboard:reply`. Only the main window runs it, and it exposes
//! nothing beyond the four dashboard keys — no arbitrary storage or file access.

import { getTauriInternals, type TauriInternals } from './bridge'

export const DASHBOARD_REQUEST_EVENT = 'researchos:dashboard:request'
export const DASHBOARD_REPLY_EVENT = 'researchos:dashboard:reply'

export interface DashboardUpdateRequest {
	pinned?: string[]
	capture?: string | null
}

interface DashboardRequest {
	id: string
	op: 'read' | 'update'
	root: string
	projectId?: string
	update?: DashboardUpdateRequest
}

interface DashboardSnapshot {
	pinned: string[]
	capture: string | null
	recent: unknown[]
	positions: unknown[]
}

interface DashboardReply {
	id: string
	snapshot?: DashboardSnapshot
	ok?: boolean
	message?: string
}

const PINNED_PREFIX = 'researchos.home.pinned:'
const CAPTURE_PREFIX = 'researchos.home.capture:'
const RECENT_PREFIX = 'researchos.recent-work.v1:'
const POSITIONS_PREFIX = 'researchos.positions.v1:'

function parseStored<T>(storage: Storage, key: string, fallback: T): T {
	const raw = storage.getItem(key)
	if (raw === null) return fallback
	try {
		return JSON.parse(raw) as T
	} catch {
		return fallback
	}
}

function stringList(value: unknown): string[] {
	return Array.isArray(value) ? value.filter((item): item is string => typeof item === 'string') : []
}

function objectList(value: unknown): unknown[] {
	return Array.isArray(value) ? value : []
}

function readSnapshot(storage: Storage, root: string, projectId?: string): DashboardSnapshot {
	const pinned = stringList(parseStored<unknown>(storage, `${PINNED_PREFIX}${root}`, []))
	// HomeProjectActions stores the bare project id here, not JSON.
	const capture = storage.getItem(`${CAPTURE_PREFIX}${root}`)
	const recent = objectList(parseStored<unknown>(storage, `${RECENT_PREFIX}${root}`, []))
	const positions =
		projectId === undefined
			? []
			: objectList(
					parseStored<unknown>(storage, `${POSITIONS_PREFIX}${JSON.stringify([root, projectId])}`, [])
				)
	return {
		pinned,
		capture,
		recent,
		positions
	}
}

/** Mirrors the preload: write, then notify same-window listeners. */
function writeKey(storage: Storage, key: string, value: string | null): void {
	const previous = storage.getItem(key)
	if (value === null) storage.removeItem(key)
	else storage.setItem(key, value)
	window.dispatchEvent(
		new StorageEvent('storage', {
			key,
			newValue: value,
			oldValue: previous,
			storageArea: storage
		})
	)
}

function applyUpdate(storage: Storage, root: string, update: DashboardUpdateRequest): void {
	if (update.pinned !== undefined) {
		writeKey(storage, `${PINNED_PREFIX}${root}`, JSON.stringify(update.pinned))
	}
	if (update.capture !== undefined) {
		writeKey(storage, `${CAPTURE_PREFIX}${root}`, update.capture)
	}
}

/** Tauri hands the handler its event object; tests may hand the payload. */
function callbackPayload(raw: unknown): unknown {
	return raw !== null && typeof raw === 'object' && 'payload' in raw ? raw.payload : raw
}

async function respond(
	internals: TauriInternals,
	storage: Storage,
	raw: unknown
): Promise<void> {
	const request = raw as Partial<DashboardRequest> | null | undefined
	const id = typeof request?.id === 'string' ? request.id : ''
	if (id.length === 0) return
	let reply: DashboardReply
	try {
		const root = typeof request?.root === 'string' ? request.root.trim() : ''
		if (root.length === 0) throw new Error('Invalid dashboard root')
		if (request?.op === 'read') {
			reply = { id, snapshot: readSnapshot(storage, root, request.projectId) }
		} else if (request?.op === 'update' && request.update) {
			applyUpdate(storage, root, request.update)
			reply = { id, ok: true }
		} else {
			throw new Error('Unknown dashboard op')
		}
	} catch (error) {
		reply = { id, ok: false, message: error instanceof Error ? error.message : 'Dashboard request failed' }
	}
	await internals.invoke('plugin:event|emit', {
		event: DASHBOARD_REPLY_EVENT,
		payload: reply
	})
}

async function unlisten(internals: TauriInternals, eventId: number): Promise<void> {
	await internals.invoke('plugin:event|unlisten', {
		event: DASHBOARD_REQUEST_EVENT,
		eventId
	})
}

/**
 * Installs the responder and returns its teardown. An unsubscribe that happens
 * before the native listener resolves still removes it, exactly like the
 * bridge's event subscriptions.
 */
export function installDashboardLocal(options: {
	internals?: TauriInternals
	storage?: Storage
} = {}): () => void {
	const internals = options.internals ?? getTauriInternals()
	if (!internals) return () => {}
	const storage = options.storage ?? window.localStorage
	let active = true
	let eventId: number | null = null
	const handler = internals.transformCallback((raw) => {
		void respond(internals, storage, callbackPayload(raw))
	})
	void internals
		.invoke<number>('plugin:event|listen', {
			event: DASHBOARD_REQUEST_EVENT,
			target: { kind: 'Any' },
			handler
		})
		.then((id) => {
			eventId = id
			if (!active) {
				eventId = null
				void unlisten(internals, id)
			}
		})
		.catch(() => {
			active = false
		})
	return () => {
		active = false
		if (eventId !== null) {
			const id = eventId
			eventId = null
			void unlisten(internals, id)
		}
	}
}
