/**
 * One-shot export of the renderer-owned state that the Tauri build cannot read
 * by itself: note drafts and the home/recent/positions mirrors all live in the
 * Electron profile's localStorage, not in SQLite.
 *
 * This is the only sanctioned bridge for that state during the Tauri migration.
 * It is inert unless `RESEARCHOS_TAURI_DRAFT_EXPORT` names an output file, it
 * never leaves the machine, and it writes exactly what the renderer already
 * shows: the same keys the preload exposes to the Tauri `DashboardPort`.
 *
 * A test export requires RESEARCHOS_ISOLATED_ROOT with the
 * workspace, user-data directory and one unused export path inside it.
 */

import { app, type BrowserWindow } from 'electron'
import { realpathSync, writeFileSync } from 'node:fs'
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from 'node:path'

/** Prefixes the renderer owns; everything else in localStorage is left alone. */
const OWNED_PREFIXES = [
  'researchos.draft.v1:',
  'researchos.home.pinned:',
  'researchos.home.capture:',
  'researchos.recent-work.v1:',
  'researchos.positions.v1:'
] as const

interface ExportedEntry {
  key: string
  /** Raw string as stored; the renderer owns the encoding. */
  value: string
}

interface ExportedState {
  format: 'researchos.renderer-state.v1'
  root: string
  exportedAt: string
  /** Renderer origin the keys came from (`file://` in a packaged Electron build). */
  origin: string
  entries: ExportedEntry[]
}

function isOwned(key: string, root: string): boolean {
  if (key === 'researchos.home.pinned:' + root ||
      key === 'researchos.home.capture:' + root ||
      key === 'researchos.recent-work.v1:' + root) return true
  const prefix = key.startsWith('researchos.draft.v1:') ? 'researchos.draft.v1:' : 'researchos.positions.v1:'
  if (!key.startsWith(prefix)) return false
  const parts: unknown = JSON.parse(key.slice(prefix.length))
  if (!Array.isArray(parts)) throw new Error('Invalid renderer key')
  return prefix === 'researchos.draft.v1:'
    ? parts[0] === 'noteDraft' && parts[1] === root
    : parts[0] === root
}

function inside(base: string, path: string): boolean {
  const delta = relative(base, path)
  return delta !== '' && delta !== '..' && !delta.startsWith('..' + sep) && !isAbsolute(delta)
}

/**
 * Collects the renderer-owned keys. Runs in the renderer, so it sees exactly the
 * storage the preload sees — no LevelDB parsing, no guessing at file layouts.
 */
const COLLECT = `(() => {
  const owned = ${JSON.stringify(OWNED_PREFIXES)};
  const entries = [];
  for (let index = 0; index < window.localStorage.length; index += 1) {
    const key = window.localStorage.key(index);
    if (key === null) continue;
    if (!owned.some((prefix) => key.startsWith(prefix))) continue;
    const value = window.localStorage.getItem(key);
    entries.push({ key, value: value === null ? '' : value });
  }
  return { entries, origin: window.location.origin };
})()`

/**
 * Exports and quits when `RESEARCHOS_TAURI_DRAFT_EXPORT` names a file. Returns
 * `true` when an export was requested, so the caller can skip the rest of the UI.
 */
export async function exportRendererState(window: BrowserWindow, root: string | null): Promise<boolean> {
  const requested = process.env.RESEARCHOS_TAURI_DRAFT_EXPORT?.trim() ?? ''
  if (requested === '') return false
  const target = resolve(requested)

  try {
    const isolationRoot = process.env.RESEARCHOS_ISOLATED_ROOT
    if (!isolationRoot || !isAbsolute(isolationRoot) || !root) throw new Error('Isolated workspace required')
    const base = realpathSync.native(isolationRoot)
    const output = join(realpathSync.native(dirname(target)), basename(target))
    const workspace = realpathSync.native(root)
    if (!inside(base, workspace) || !inside(base, realpathSync.native(app.getPath('userData'))) ||
        !inside(base, output) || inside(workspace, output)) throw new Error('Invalid export path')
    const raw: unknown = await window.webContents.executeJavaScript(COLLECT, true)
    const collected = raw as { entries?: unknown; origin?: unknown }
    if (!Array.isArray(collected.entries)) throw new Error('Missing renderer entries')
    const entries = (collected.entries as ExportedEntry[]).filter((entry) => isOwned(entry.key, root))
    const state: ExportedState = {
      format: 'researchos.renderer-state.v1',
      root,
      exportedAt: new Date().toISOString(),
      origin: typeof collected.origin === 'string' ? collected.origin : '',
      entries
    }
    writeFileSync(output, JSON.stringify(state, null, 2), { encoding: 'utf8', flag: 'wx', mode: 0o600 })
    console.log(`[draft-export] wrote ${entries.length} entries`)
  } catch {
    console.error('[draft-export] failed to export the isolated workspace')
    app.exit(1)
    return true
  }
  app.quit()
  return true
}
