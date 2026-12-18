import { randomUUID } from 'node:crypto'
import type { SavedSearchQuery, SearchPreferences, SearchPreferencesAction } from '@researchos/shared'
import { SettingsStore } from '../../settings'
import type { SearchEngine } from './engine'
import { searchPreferencesSchema } from '../../validation/search'
import { AppErrorCode, appError } from '../../errors'

const key = 'search.preferences'

function settings(engine: SearchEngine): SettingsStore {
  return new SettingsStore(engine.workspace.global.db, 'workspace', engine.cfg.clock)
}

const sameQuery = (a: SavedSearchQuery, b: SavedSearchQuery): boolean =>
  a.query === b.query && a.scope === b.scope && (a.projectId ?? null) === (b.projectId ?? null) &&
  JSON.stringify(a.filters ?? {}) === JSON.stringify(b.filters ?? {})

export function searchPreferences(engine: SearchEngine): SearchPreferences {
  return searchPreferencesSchema.parse(settings(engine).getJson(key) ??
    { saved: [], history: [], rememberHistory: false })
}

export function updateSearchPreferences(engine: SearchEngine, change: SearchPreferencesAction): SearchPreferences {
  const store = settings(engine)
  const current = searchPreferences(engine)
  switch (change.action) {
    case 'migrate':
      if (store.getBoolean('search.preferences_migrated',false)) return current
      if (store.get(key) === undefined) current.rememberHistory = change.preferences.rememberHistory
      for (const list of ['saved','history'] as const) {
        current[list] = [...current[list], ...change.preferences[list].filter(entry=>!current[list].some(item=>sameQuery(entry,item)))]
          .slice(0,list==='history'?20:500)
      }
      engine.workspace.global.db.transaction(() => {
        store.setJson(key,current)
        store.set('search.preferences_migrated','1')
      })()
      return current
    case 'save':
    case 'remember': {
      const entry = change.entry
      if (entry.scope === 'project' && !engine.projectIds().includes(entry.projectId ?? '')) {
        throw appError(AppErrorCode.NotFound, '搜索项目不存在')
      }
      if (change.action === 'remember' && !current.rememberHistory) return current
      const list = change.action === 'save' ? 'saved' : 'history'
      const items = current[list]
      current[list] = [{ ...entry, id: randomUUID() }, ...items.filter(item => !sameQuery(item, entry))]
        .slice(0, list === 'history' ? 20 : 500)
      break
    }
    case 'clear_history': current.history = []; break
    case 'clear_saved': current.saved = []; break
    case 'history_enabled': current.rememberHistory = change.enabled; break
  }
  store.setJson(key, current)
  return current
}
