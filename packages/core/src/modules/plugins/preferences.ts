import { createHash, randomUUID } from 'node:crypto'

import type { PluginSettingChange, PluginSettings } from '@researchos/shared'
import { AppErrorCode, appError } from '../../errors'
import type { SettingsStore } from '../../settings'
import type { SecretStore } from '../ai/secrets'
import type { PluginRecord } from './store'

interface Binding { host: string; nonce: string }
interface Saved {
  values: PluginSettings['values']
  bindings: Record<string, Binding>
}

const digest = (value: string) => createHash('sha256').update(value).digest('hex')
const key = (pluginId: string) => 'plugins.preferences.p' + digest(pluginId)
const invalid = () => appError(AppErrorCode.InvalidArgument, 'Invalid or outdated plugin setting')
const unbound = () => appError(AppErrorCode.SecretUnavailable, 'Plugin token is not bound')

/** Keep the workspace and keyring layout in sync with the native host. */
export class PluginPreferences {
  constructor(
    private readonly root: string,
    private readonly settings: SettingsStore,
    private readonly vault: SecretStore
  ) {}

  private ref(pluginId: string, id: string, binding: Binding): string {
    return digest(JSON.stringify([this.root, pluginId, id, binding.host, binding.nonce]))
  }

  private load(pluginId: string): Saved {
    return this.settings.getJson<Saved>(key(pluginId)) ?? { values: {}, bindings: {} }
  }

  async view(record: PluginRecord, saved = this.load(record.id)): Promise<PluginSettings> {
    const values: PluginSettings['values'] = {}
    const boundSecrets: string[] = []
    for (const field of record.contributions.settings ?? []) {
      const { id } = field
      const value = saved.values[id]
      if (field.type === 'secret') {
        const binding = saved.bindings[id]
        if (binding?.host === field.host && await this.vault.get(this.ref(record.id, id, binding))) {
          boundSecrets.push(id)
        }
      } else if (field.type === 'boolean' ? typeof value === 'boolean' : typeof value === 'string') {
        values[id] = value!
      }
    }
    return { values, boundSecrets }
  }

  async bearer(record: PluginRecord, id: string, url: URL): Promise<string> {
    const field = record.contributions.settings?.find(f => f.id === id)
    const binding = this.load(record.id).bindings[id]
    if (field?.type !== 'secret' || !binding || field.host !== binding.host) throw unbound()
    if (url.protocol !== 'https:' || url.port || url.hostname !== field.host || url.username || url.password) {
      throw appError(AppErrorCode.Forbidden, 'Token destination is not authorized')
    }
    const token = await this.vault.get(this.ref(record.id, id, binding))
    if (!token) throw unbound()
    return token
  }

  async update(record: PluginRecord, changes: PluginSettingChange[]): Promise<PluginSettings> {
    const original = this.settings.get(key(record.id))
    const saved = this.load(record.id)
    const staged = new Map<string, string>()
    const replaced: string[] = []
    const seen = new Set<string>()
    if (!changes.length || changes.length > 32) throw invalid()
    for (const change of changes) {
      const { id } = change
      const field = record.contributions.settings?.find(f => f.id === id)
      if (seen.has(id) || !field || field.type !== change.type) throw invalid()
      seen.add(id)
      const old = saved.bindings[id]
      if (Object.hasOwn(saved.bindings, id) && old) replaced.push(this.ref(record.id, id, old))
      delete saved.bindings[id]
      if (change.type === 'secret') {
        if (field.type !== 'secret' || change.host !== field.host) throw invalid()
        delete saved.values[id]
        if (change.value === null) continue
        if (typeof change.value !== 'string' || !/^[!-~]{1,2048}$/.test(change.value)) throw invalid()
        const binding = { host: change.host, nonce: randomUUID() }
        staged.set(this.ref(record.id, id, binding), change.value)
        saved.bindings[id] = binding
      } else {
        if (change.type === 'text' ? typeof change.value !== 'string' || change.value.length > 4096
          : typeof change.value !== 'boolean') throw invalid()
        saved.values[id] = change.value
      }
    }
    let view: PluginSettings
    try {
      for (const [ref, token] of staged) await this.vault.set(ref, token)
      view = await this.view(record, saved)
      if (original !== this.settings.get(key(record.id))) throw invalid()
      this.settings.setJson(key(record.id), saved)
    } catch (error) {
      await Promise.allSettled([...staged.keys()].map(ref => this.vault.delete(ref)))
      throw error
    }
    await Promise.allSettled(replaced.map(ref => this.vault.delete(ref)))
    return view
  }

  async forget(pluginId: string): Promise<void> {
    const { bindings } = this.load(pluginId)
    this.settings.delete(key(pluginId))
    await Promise.allSettled(Object.entries(bindings).map(([id, binding]) =>
      this.vault.delete(this.ref(pluginId, id, binding))))
  }
}
