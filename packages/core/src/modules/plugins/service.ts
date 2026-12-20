import { existsSync, lstatSync, mkdirSync, realpathSync, renameSync, rmSync } from 'node:fs'
import * as path from 'node:path'

import type {
  PluginActivationMode,
  PluginSettingChange,
  PluginSettings,
  PluginCommandView,
  PluginContributions,
  PluginInfo,
  PluginManifest,
  PluginPermission,
  PluginRpcMethod
} from '@researchos/shared'
import { isPluginWritePermission } from '@researchos/shared'

import { type Clock, SystemClock } from '../../clock'
import { ConfirmService } from '../../confirm'
import { AppErrorCode, appError } from '../../errors'
import type { Logger } from '../../logger'
import type { Paths } from '../../paths'
import { SettingsStore } from '../../settings'
import { KeyringSecretStore, type SecretStore } from '../ai/secrets'
import { PluginPreferences } from './preferences'
import { activationKey, activationPolicy, matchesEntry } from './activation'
import type { GlobalHandle } from '../../workspace/handle'
import { PluginCommandRegistry } from './commands'
import type { DeclarativeImportResult, PluginRuleSink, PluginSkillSink } from './declarative'
import { importDeclarative } from './declarative'
import { invalidManifest, pluginConflict } from './errors'
import {
  MANIFEST_FILE,
  MAX_MAIN_BYTES,
  normalizedContributions,
  parseManifestDocument,
  validateManifestSemantics
} from './manifest'
import {
  missingPermissions,
  newlyGrantedWriteScopes,
  normalizeGranted,
  normalizeNetworkDomains,
  scopesSatisfied
} from './permissions'
import type { PluginAuditEntry, PluginFetch, PluginRpcHandler } from './rpc'
import { PluginRpcRouter } from './rpc'
import {
  isInside,
  materializePluginSource,
  readRegularFile,
  requirePluginFile
} from './source'
import { PluginStorageStore } from './storage'
import type { PluginRecord, PluginSourceInfo } from './store'
import { PluginStore, recordFromManifest, toPluginInfo } from './store'
import { PluginBlobStore } from './blobs'
import {
  PluginFilesService,
  type PluginHostOperations,
  type PluginWatchGateway
} from './files'
import { PluginPromptBroker, type PluginPromptPresenter } from './prompt'
import type { PluginAiHost } from './rpc'

export interface PluginRuntimeStart {
  pluginId: string
  pluginDir: string
  mainPath: string
  rendererPath: string | null
  version: string
  permissions: readonly PluginPermission[]
  networkDomains: readonly string[]
}

/** The utility-process host (desktop) or a test double. */
export interface PluginRuntime {
  start(plugin: PluginRuntimeStart): Promise<void>
  stop(pluginId: string, reason?: string): Promise<void>
  isRunning(pluginId: string): boolean
  /** Host → plugin event push; absent in test doubles without events. */
  emitEvent?(pluginId: string, event: { type: string; payload?: unknown }): boolean
}

export interface PluginWorkspace {
  root: string
  paths: Paths
  global: GlobalHandle
}

export interface PluginServiceOptions {
  pluginSecrets?: SecretStore
  workspace: PluginWorkspace
  runtime: PluginRuntime
  clock?: Clock
  logger?: Logger
  confirm?: ConfirmService
  skills?: PluginSkillSink
  rules?: PluginRuleSink
  rpcHandlers?: Partial<Record<PluginRpcMethod, PluginRpcHandler>>
  fetchImpl?: PluginFetch
  clipboard?: { write(text: string): void | Promise<void> }
  notifications?: { show(title: string, body: string): void | Promise<void> }
  editor?: { insertText(text: string): void | Promise<void> }
  audit?: (entry: PluginAuditEntry) => void
  /** Renderer notification (`plugins.changed`); never throws into the service. */
  onChange?: (info?: PluginInfo) => void
  onRuntimeChange?: (pluginId: string, manifest?: Pick<PluginManifest, 'main' | 'renderer'>) => void
  onActivation?: (pluginId: string, trigger: string, elapsedMs: number, running: number) => void
  /** Host capabilities; desktop supplies the native halves. */
  files?: PluginFilesService
  blobs?: PluginBlobStore
  watch?: PluginWatchGateway
  prompts?: PluginPromptBroker
  promptPresenter?: PluginPromptPresenter
  pluginName?: (pluginId: string) => string
  host?: PluginHostOperations
  ai?: PluginAiHost
}

export interface EnableOptions {
  /** Full grant set approved by the permission prompt. */
  permissions?: readonly PluginPermission[]
  networkDomains?: readonly string[]
  confirmationToken?: string
  /** Set only by the IPC layer after the renderer's write-scope dialog. */
  confirmWriteScopes?: boolean
}

export interface InstallOptions extends EnableOptions {
  enable?: boolean
  /** Provenance of a market or GitHub install. */
  source?: PluginSourceInfo
}

/** An update keeps its provenance; only the grant set can change with it. */
export type UpdateOptions = EnableOptions

interface LoadedPlugin {
  manifest: PluginManifest
  contributions: PluginContributions
}

/**
 * Owns the plugin registry and lifecycle. The host implements `PluginRuntime` and
 * weekly/experiments contributions arrive through narrow sinks.
 */
export class PluginService {
  private readonly workspace: PluginWorkspace
  private readonly store: PluginStore
  private readonly runtime: PluginRuntime
  private readonly clock: Clock
  private readonly logger: Logger | undefined
  private readonly confirm: ConfirmService
  private readonly settings: SettingsStore
  private readonly preferences: PluginPreferences
  private readonly registered = new Map<string, LoadedPlugin>()
  private readonly active = new Set<string>()
  private readonly starting = new Map<string, Promise<void>>()
  private closed = false
  private readonly commands = new PluginCommandRegistry()
  private readonly rpc: PluginRpcRouter
  private readonly declarative = new Map<string, DeclarativeImportResult>()
  private readonly options: PluginServiceOptions
  private readonly files: PluginFilesService
  private readonly blobs: PluginBlobStore
  private readonly prompts: PluginPromptBroker

  constructor(options: PluginServiceOptions) {
    this.options = options
    this.workspace = options.workspace
    this.store = new PluginStore(options.workspace.global)
    this.runtime = options.runtime
    this.clock = options.clock ?? new SystemClock()
    this.settings = new SettingsStore(this.workspace.global.db, 'workspace', this.clock)
    this.preferences = new PluginPreferences(this.workspace.root, this.settings,
      options.pluginSecrets ?? new KeyringSecretStore('ResearchOS.Plugin'))
    this.logger = options.logger
    this.confirm = options.confirm ?? new ConfirmService({ clock: this.clock })
    this.files =
      options.files ?? new PluginFilesService({ global: options.workspace.global, clock: this.clock })
    this.blobs =
      options.blobs ?? new PluginBlobStore({ pluginsRoot: this.pluginsRoot(), files: this.files })
    this.prompts = options.prompts ?? new PluginPromptBroker()
    this.rpc = new PluginRpcRouter({
      preferences: this.preferences,
      store: this.store,
      projectWritable: projectId => {
        const status = this.workspace.global.db.prepare('SELECT status FROM projects WHERE id=?').pluck().get(projectId)
        // A hostless storage service may manage cache keys left by deleted projects.
        return status === 'active' || (status === undefined && !options.host?.context)
      },
      backgroundApproved: id => {
        const loaded = this.registered.get(id)
        return !!loaded && this.policy(loaded).backgroundApproved
      },
      paths: options.workspace.paths,
      storage: new PluginStorageStore(options.workspace.global, this.clock),
      files: this.files,
      blobs: this.blobs,
      prompts: this.prompts,
      ...(options.watch === undefined ? {} : { watch: options.watch }),
      ...(options.promptPresenter === undefined
        ? {}
        : { promptPresenter: options.promptPresenter }),
      ...(options.pluginName === undefined ? {} : { pluginName: options.pluginName }),
      ...(options.host === undefined ? {} : { host: options.host }),
      ...(options.ai === undefined ? {} : { ai: options.ai }),
      handlers: options.rpcHandlers,
      fetchImpl: options.fetchImpl,
      clipboard: options.clipboard,
      notifications: options.notifications,
      editor: options.editor,
      logger: options.logger,
      audit: (entry) => {
        this.logger?.info('plugin audit', {
          pluginId: entry.pluginId,
          method: entry.method,
          actor: entry.actor,
          summary: entry.summary
        })
        options.audit?.(entry)
      },
      onTimeout: (pluginId, method) => {
        this.logger?.error('plugin RPC timed out; disabling plugin', { pluginId, method })
        void this.disable(pluginId, `RPC timeout: ${method}`).catch(() => undefined)
      }
    })
  }

  list(): PluginInfo[] {
    return this.store.list().map(record => this.info(record))
  }

  runningIds(): string[] {
    return [...this.active].filter(id => this.runtime.isRunning(id))
  }

  /** Reopen a previously running child during workspace migration, without replaying its command. */
  async resume(pluginId: string): Promise<void> {
    const loaded = this.registered.get(pluginId)
    if (loaded) await this.start(loaded, 'resume')
  }

  get(pluginId: string): PluginInfo {
    return this.info(this.store.require(pluginId))
  }

  /** Host services, exposed for IPC bridges and tests. */
  get filesService(): PluginFilesService {
    return this.files
  }

  get blobStore(): PluginBlobStore {
    return this.blobs
  }

  get promptBroker(): PluginPromptBroker {
    return this.prompts
  }

  getSettings(pluginId: string): Promise<PluginSettings> {
    return this.preferences.view(this.store.require(pluginId))
  }

  updateSettings(pluginId: string, changes: PluginSettingChange[]): Promise<PluginSettings> {
    return this.preferences.update(this.store.require(pluginId), changes)
  }

  commandsList(): PluginCommandView[] {
    return this.commands.list()
  }

  /** Installs a folder or zip source; the row stays disabled until approval. */
  async install(sourcePath: string, options: InstallOptions = {}): Promise<PluginInfo> {
    const stagingRoot = this.stagingRoot()
    mkdirSync(stagingRoot, { recursive: true, mode: 0o755 })
    const temporary = path.join(stagingRoot, `.inspect-${randomSuffix()}`)
    let staged: string | null = null
    try {
      materializePluginSource(sourcePath, temporary)
      const loaded = this.loadFromDirectory(temporary)
      const record = recordFromManifest(
        loaded.manifest,
        loaded.contributions,
        this.clock.now(),
        options.source
      )
      if (this.store.get(record.id) !== undefined) {
        pluginConflict(`plugin ${record.id} is already installed`, { pluginId: record.id })
      }
      const destination = this.pluginDir(record.id)
      if (existsSync(destination)) {
        pluginConflict(`plugin folder ${record.id} already exists`, { pluginId: record.id })
      }
      staged = path.join(stagingRoot, record.id)
      rmSync(staged, { recursive: true, force: true })
      renameSync(temporary, staged)
      renameSync(staged, destination)
      staged = null
      try {
        this.store.insert(record, this.clock.now())
      } catch (error) {
        rmSync(destination, { recursive: true, force: true })
        pluginConflict(`plugin ${record.id} cannot be registered`, {
          pluginId: record.id,
          cause: error instanceof Error ? error.message : String(error)
        })
      }
      const installed = this.store.require(record.id)
      if (options.permissions !== undefined || options.networkDomains !== undefined) {
        // A market install carries the grant set the human just approved, so
        // Install and enable are one step.
        return this.enable(record.id, options)
      }
      if (options.enable === true && installed.permissions.length === 0) {
        return this.enable(record.id)
      }
      if (options.enable === true) {
        this.store.setRuntimeState(
          record.id,
          { warnings: ['permission approval is required before enabling'] },
          this.clock.now()
        )
      }
      this.emitChanged()
      return this.get(record.id)
    } finally {
      rmSync(temporary, { recursive: true, force: true })
      if (staged !== null) rmSync(staged, { recursive: true, force: true })
    }
  }

  /**
   * Validates a source folder or zip and reports what it contains, without
   * touching the registry. The market uses this to compare an update candidate
   * against the current grants before deciding to install it.
   */
  inspect(sourcePath: string): { manifest: PluginManifest; contributions: PluginContributions } {
    const stagingRoot = this.stagingRoot()
    mkdirSync(stagingRoot, { recursive: true, mode: 0o755 })
    const temporary = path.join(stagingRoot, `.inspect-${randomSuffix()}`)
    try {
      materializePluginSource(sourcePath, temporary)
      const loaded = this.loadFromDirectory(temporary)
      return { manifest: loaded.manifest, contributions: loaded.contributions }
    } finally {
      rmSync(temporary, { recursive: true, force: true })
    }
  }

  async enable(pluginId: string, options: EnableOptions = {}): Promise<PluginInfo> {
    const record = this.store.require(pluginId)
    if (this.closed) throw appError(AppErrorCode.NotWorkspace, 'plugin workspace is closed')
    if (record.enabled && this.registered.has(pluginId)) {
      await this.starting.get(pluginId)
      return this.get(pluginId)
    }
    const loaded = this.loadInstalled(record)

    let granted = record.granted
    if (options.permissions !== undefined) {
      granted = normalizeGranted(loaded.manifest.permissions, options.permissions)
    } else {
      const missing = missingPermissions(loaded.manifest.permissions, granted)
      if (missing.length > 0) {
        throw appError(
          AppErrorCode.UserConfirmationRequired,
          `plugin ${pluginId} needs permission approval: ${missing.join(', ')}`,
          { pluginId, missing, permissions: [...loaded.manifest.permissions] }
        )
      }
    }
    const networkDomains =
      options.networkDomains !== undefined
        ? normalizeNetworkDomains(options.networkDomains)
        : [...record.networkDomains]
    if (granted.includes('network') && networkDomains.length === 0) {
      throw appError(AppErrorCode.InvalidArgument, 'network permission needs at least one allowed domain', {
        field: 'networkDomains'
      })
    }
    const newWrites = newlyGrantedWriteScopes(record.granted, granted)
    if (newWrites.length > 0) {
      this.consumeWriteConfirmation(pluginId, newWrites, options.confirmationToken, options.confirmWriteScopes)
    }

    this.store.setGrants(pluginId, granted, networkDomains, this.clock.now())
    this.store.setEnabled(pluginId, true, this.clock.now())
    try {
      this.register(loaded, granted)
      if (this.policy(loaded).workspace) await this.start(loaded, 'onWorkspaceOpen')
    } catch (error) {
      // Roll back grants only on a failed initial enable. Late failures stay retryable.
      if (!this.closed && this.store.require(pluginId).enabled) {
        this.unregister(pluginId)
        this.store.setGrants(pluginId, record.granted, record.networkDomains, this.clock.now())
        this.store.setEnabled(pluginId, false, this.clock.now(), messageOf(error))
        this.emitChanged()
      }
      throw error
    }
    this.emitChanged()
    return this.get(pluginId)
  }

  /** Restore declarations before launching any scripts. One bad install cannot block the workspace. */
  async openWorkspace(): Promise<void> {
    if (this.closed) return
    const eager: LoadedPlugin[] = []
    for (const record of this.store.list()) {
      if (!record.enabled || this.registered.has(record.id)) continue
      try {
        const loaded = this.loadInstalled(record)
        this.register(loaded, record.granted)
        if (this.policy(loaded).workspace) eager.push(loaded)
      } catch (error) {
        this.unregister(record.id)
        this.store.setEnabled(record.id, false, this.clock.now(), messageOf(error))
        this.emitChanged()
      }
    }
    await Promise.allSettled(eager.map(loaded => this.start(loaded, 'onWorkspaceOpen')))
  }

  async setActivation(pluginId: string, mode: PluginActivationMode, confirmBackground = false): Promise<PluginInfo> {
    const record = this.store.require(pluginId)
    const loaded = this.registered.get(pluginId) ?? this.loadInstalled(record)
    const events = loaded.manifest.activationEvents
    const needsApproval = mode === 'workspace' || (mode === 'developer' &&
      (events === undefined || events.some(event => event === 'onWorkspaceOpen' || event.startsWith('onEvent:'))))
    if (needsApproval && !confirmBackground) {
      throw appError(AppErrorCode.UserConfirmationRequired, 'background activation requires confirmation', { pluginId })
    }
    this.settings.set(activationKey(pluginId), mode === 'developer' && confirmBackground ? 'approved' : mode)
    try {
      if (record.enabled) {
        await this.stop(pluginId, 'activation changed')
        if (this.policy(loaded).workspace) await this.start(loaded, 'onWorkspaceOpen')
      }
    } finally {
      this.emitChanged()
    }
    return this.get(pluginId)
  }

  async activate(pluginId: string, kind: 'panel' | 'command', id: string): Promise<{ activated: boolean }> {
    const loaded = this.registered.get(pluginId)
    if (!loaded || this.closed) throw appError(AppErrorCode.Forbidden, 'plugin is not enabled', { pluginId })
    const record = this.store.require(pluginId)
    const { contributions, manifest } = loaded
    const panel = contributions.sidebar?.find(item => item.id === id) ??
      contributions.inspector?.find(item => item.id === id)
    const available = kind === 'command'
      ? this.commands.forPlugin(pluginId).some(item => item.id === id)
      : panel !== undefined && scopesSatisfied(panel.permissions ?? [], record.granted)
    if (!record.enabled || !available ||
        (!this.runtime.isRunning(pluginId) &&
        !matchesEntry(manifest.activationEvents, this.policy(loaded).mode, kind, id))) {
      throw appError(AppErrorCode.Forbidden, 'plugin entry is unavailable', { pluginId, kind, id })
    }
    await this.start(loaded, `${kind}:${id}`)
    if (kind === 'command') {
      if (!this.commands.forPlugin(pluginId).some(item => item.id === id) ||
          !this.runtime.emitEvent?.(pluginId, { type: 'plugin.command', payload: { commandId: id } })) {
        throw appError(AppErrorCode.ExternalUnavailable, 'plugin command could not be delivered', { pluginId, id })
      }
    }
    return { activated: true }
  }

  async disable(pluginId: string, reason?: string): Promise<PluginInfo> {
    this.store.require(pluginId)
    this.store.setEnabled(pluginId, false, this.clock.now(), reason ?? null)
    this.unregister(pluginId)
    await this.stop(pluginId, reason)
    this.emitChanged()
    return this.get(pluginId)
  }

  /**
   * Stages, validates, swaps atomically and re-enables. Any failure restores the
   * previous folder and row, including its enabled state.
   */
  async update(
    pluginId: string,
    sourcePath: string,
    options: UpdateOptions = {}
  ): Promise<PluginInfo> {
    const previous = this.store.require(pluginId)
    const stagingRoot = this.stagingRoot()
    mkdirSync(stagingRoot, { recursive: true, mode: 0o755 })
    const temporary = path.join(stagingRoot, `.inspect-${randomSuffix()}`)
    const staged = path.join(stagingRoot, `${pluginId}.update-${randomSuffix()}`)
    const destination = this.pluginDir(pluginId)
    const backup = path.join(stagingRoot, `${pluginId}.backup-${randomSuffix()}`)
    let movedOld = false
    let movedNew = false
    let restoreActivation: (() => void) | undefined
    const wasEnabled = previous.enabled
    try {
      materializePluginSource(sourcePath, temporary)
      const loaded = this.loadFromDirectory(temporary)
      if (loaded.manifest.id !== pluginId) {
        invalidManifest(`update source id ${loaded.manifest.id} does not match ${pluginId}`, {
          expected: pluginId,
          actual: loaded.manifest.id
        })
      }
      if (loaded.manifest.version === previous.version) {
        pluginConflict(`plugin ${pluginId} version ${previous.version} is already installed`, {
          pluginId,
          version: previous.version
        })
      }
      renameSync(temporary, staged)
      if (wasEnabled) await this.disable(pluginId, 'update')
      renameSync(destination, backup)
      movedOld = true
      renameSync(staged, destination)
      movedNew = true
      const next: PluginRecord = {
        ...previous,
        ...recordFromManifest(loaded.manifest, loaded.contributions, this.clock.now()),
        installedAt: previous.installedAt,
        enabled: false,
        granted: previous.granted,
        networkDomains: previous.networkDomains,
        warnings: [],
        lastError: null
      }
      restoreActivation = this.preserveActivation(previous, loaded.manifest)
      this.store.replaceSnapshot(next, this.clock.now())
      const granted =
        options.permissions === undefined
          ? previous.granted
          : normalizeGranted(loaded.manifest.permissions, options.permissions)
      const networkDomains =
        options.networkDomains === undefined
          ? previous.networkDomains
          : normalizeNetworkDomains(options.networkDomains)
      this.store.setGrants(pluginId, granted, networkDomains, this.clock.now())
      if (wasEnabled) {
        await this.enable(pluginId, {
          ...options,
          permissions: granted,
          networkDomains
        })
      }
      // The offer is spent: an installed newer version clears both markers.
      this.store.setCheckResult(
        pluginId,
        { availableVersion: null, updateRequiresApproval: false },
        this.clock.now()
      )
      rmSync(backup, { recursive: true, force: true })
      this.emitChanged()
      return this.info(this.store.require(pluginId))
    } catch (error) {
      try {
        await this.stop(pluginId, 'update-rollback')
      } catch {
        // The rollback must continue even when the new runtime refuses to stop.
      }
      this.unregister(pluginId)
      if (movedNew) rmSync(destination, { recursive: true, force: true })
      if (movedOld) {
        try {
          renameSync(backup, destination)
        } catch (restoreError) {
          this.logger?.error('plugin update rollback could not restore the folder', {
            pluginId,
            error: messageOf(restoreError)
          })
        }
      }
      restoreActivation?.()
      this.store.replaceSnapshot(previous, this.clock.now())
      this.store.setGrants(pluginId, previous.granted, previous.networkDomains, this.clock.now())
      this.store.setEnabled(pluginId, false, this.clock.now(), messageOf(error))
      if (wasEnabled) {
        try {
          await this.enable(pluginId, {
            permissions: previous.granted,
            networkDomains: previous.networkDomains
          })
        } catch (restoreError) {
          this.logger?.error('plugin update rollback could not re-enable', {
            pluginId,
            error: messageOf(restoreError)
          })
        }
      }
      this.emitChanged()
      throw error
    } finally {
      rmSync(temporary, { recursive: true, force: true })
      rmSync(staged, { recursive: true, force: true })
    }
  }

  async uninstall(pluginId: string): Promise<{ removed: boolean }> {
    const record = this.store.require(pluginId)
    await this.disable(pluginId, 'uninstall')
    const dir = this.pluginDir(pluginId)
    rmSync(dir, { recursive: true, force: true })
    this.store.delete(pluginId)
    this.settings.delete(activationKey(pluginId))
    await this.preferences.forget(pluginId)
    this.commands.unregister(pluginId)
    this.logger?.info('plugin uninstalled', { pluginId, version: record.version })
    this.emitChanged()
    return { removed: true }
  }

  /** Replaces grants; adding a write scope needs a fresh human confirmation. */
  setGrants(
    pluginId: string,
    permissions: readonly PluginPermission[],
    networkDomains?: readonly string[],
    confirmationToken?: string,
    confirmWriteScopes?: boolean
  ): PluginInfo {
    const record = this.store.require(pluginId)
    const granted = normalizeGranted(record.permissions, permissions)
    const domains = normalizeNetworkDomains(networkDomains ?? record.networkDomains)
    if (granted.includes('network') && domains.length === 0) {
      throw appError(AppErrorCode.InvalidArgument, 'network permission needs at least one allowed domain', {
        field: 'networkDomains'
      })
    }
    const newWrites = newlyGrantedWriteScopes(record.granted, granted)
    if (newWrites.length > 0) {
      this.consumeWriteConfirmation(pluginId, newWrites, confirmationToken, confirmWriteScopes)
    }
    this.store.setGrants(pluginId, granted, domains, this.clock.now())
    if (record.granted.includes('files.watch') && !granted.includes('files.watch')) {
      this.options.watch?.stopAll(pluginId)
    }
    if (record.enabled) {
      const blocked = this.commands.reconcile(pluginId, granted)
      if (blocked.length > 0) {
        this.logger?.info('plugin commands disabled by revoked scopes', { pluginId, blocked })
      }
      const missing = missingPermissions(record.permissions, granted)
      this.store.setRuntimeState(
        pluginId,
        { warnings: missing.length === 0 ? [] : [`missing granted scopes: ${missing.join(', ')}`] },
        this.clock.now()
      )
    }
    this.emitChanged()
    return this.info(this.store.require(pluginId))
  }

  /** Toggles background updates for one plugin; remote sources only. */
  setAutoUpdate(pluginId: string, enabled: boolean): PluginInfo {
    this.store.require(pluginId)
    this.store.setAutoUpdate(pluginId, enabled, this.clock.now())
    this.emitChanged()
    return this.info(this.store.require(pluginId))
  }

  /**
   * Stores the outcome of one update check. The changed event is emitted only
   * when the offer actually moved, so a nightly poll of current plugins does
   * not invalidate the whole plugin UI.
   */
  recordUpdateCheck(
    pluginId: string,
    result: {
      availableVersion?: string | null
      updateRequiresApproval?: boolean
      lastCheckedAt?: string | null
      lastError?: string | null
    }
  ): void {
    const before = this.store.require(pluginId)
    this.store.setCheckResult(pluginId, result, this.clock.now())
    const after = this.store.require(pluginId)
    if (
      before.availableVersion !== after.availableVersion ||
      before.updateRequiresApproval !== after.updateRequiresApproval ||
      before.lastError !== after.lastError
    ) {
      this.emitChanged()
    }
  }

  /** Hot reload entry point: re-read the manifest and restart the runtime. */
  async reload(pluginId: string): Promise<PluginInfo> {
    const previous = this.store.require(pluginId)
    const wasEnabled = previous.enabled
    const wasRunning = this.runtime.isRunning(pluginId)
    try {
      const loaded = this.loadInstalled(previous)
      if (wasEnabled) await this.disable(pluginId, 'reload')
      const next: PluginRecord = {
        ...previous,
        ...recordFromManifest(loaded.manifest, loaded.contributions, this.clock.now()),
        installedAt: previous.installedAt,
        granted: previous.granted,
        networkDomains: previous.networkDomains,
        enabled: false
      }
      this.preserveActivation(previous, loaded.manifest)
      this.store.replaceSnapshot(next, this.clock.now())
      if (wasEnabled) {
        await this.enable(pluginId, {
          permissions: previous.granted,
          networkDomains: previous.networkDomains
        })
        if (wasRunning) await this.resume(pluginId)
      } else {
        this.emitChanged()
      }
      return this.info(this.store.require(pluginId))
    } catch (error) {
      this.unregister(pluginId)
      await this.stop(pluginId, 'reload-error')
      this.store.setEnabled(pluginId, false, this.clock.now(), messageOf(error))
      this.emitChanged()
      throw error
    }
  }

  /** Only an explicitly approved matching event can wake a dormant listener. */
  async broadcastEvent(event: { type: string; payload?: unknown }): Promise<void> {
    await Promise.allSettled([...this.registered].map(async ([id, loaded]) => {
      if (!this.runtime.isRunning(id)) {
        const pending = this.starting.get(id)
        if (pending) await pending
        else {
          if (!loaded.manifest.activationEvents?.includes(`onEvent:${event.type}`) ||
              !this.policy(loaded).backgroundApproved) return
          await this.start(loaded, `onEvent:${event.type}`)
        }
      }
      if (this.registered.get(id) === loaded) this.runtime.emitEvent?.(id, event)
    }))
  }

  /** Calls from the child must not await its own startup. */
  async call(pluginId: string, method: string, params: unknown, timeoutMs?: number): Promise<unknown> {
    if (this.closed) throw appError(AppErrorCode.NotWorkspace, 'plugin workspace is closed')
    return this.rpc.call(pluginId, method, params, timeoutMs)
  }

  /** Drop registrations synchronously, before the workspace closes its database. */
  async shutdown(): Promise<void> {
    this.closed = true
    await Promise.all([...this.registered.keys()].map(pluginId => {
      this.unregister(pluginId)
      return this.stop(pluginId, 'shutdown')
    }))
  }

  private policy({ manifest }: LoadedPlugin) {
    return activationPolicy(this.settings, manifest.id, manifest.activationEvents)
  }

  private info(record: PluginRecord): PluginInfo {
    const activationEvents = record.contributions.activationEvents
    const policy = activationPolicy(this.settings, record.id, activationEvents)
    return {
      ...toPluginInfo(record),
      ...(activationEvents === undefined ? {} : { activationEvents }),
      activationMode: policy.mode,
      backgroundApproved: policy.backgroundApproved
    }
  }

  /** Dropping the opt-in field on upgrade must never imply permission to start in the background. */
  private preserveActivation(previous: PluginRecord, manifest: PluginManifest): (() => void) | undefined {
    const events = previous.contributions.activationEvents
    if (events === undefined || manifest.activationEvents !== undefined) return
    const policy = activationPolicy(this.settings, previous.id, events)
    if (policy.mode !== 'developer' || policy.backgroundApproved) return
    const key = activationKey(previous.id)
    const value = this.settings.get(key)
    this.settings.set(key, 'onDemand')
    return () => {
      if (value === undefined) this.settings.delete(key)
      else this.settings.set(key, value)
    }
  }

  private register(loaded: LoadedPlugin, granted: PluginPermission[]): void {
    const { manifest, contributions } = loaded
    const id = manifest.id
    this.commands.register(id, contributions, manifest.permissions, granted)
    const declarative = importDeclarative(this.pluginDir(id), id, {
      skills: this.options.skills,
      rules: this.options.rules
    })
    this.declarative.set(id, declarative)
    const snapshot = { ...contributions, activationEvents: manifest.activationEvents }
    const current = this.store.require(id)
    this.preserveActivation(current, manifest)
    const renderer = manifest.renderer ?? null
    if (current.renderer !== renderer) this.store.setRenderer(id, renderer, this.clock.now())
    if (JSON.stringify(current.contributions) !== JSON.stringify(snapshot) ||
        JSON.stringify(current.warnings) !== JSON.stringify(declarative.warnings)) {
      this.store.setRuntimeState(id, { warnings: declarative.warnings, contributions: snapshot }, this.clock.now())
    }
    this.registered.set(id, loaded)
  }

  private unregister(pluginId: string): void {
    this.registered.delete(pluginId)
    this.commands.unregister(pluginId)
    this.declarative.get(pluginId)?.dispose()
    this.declarative.delete(pluginId)
  }

  private start(loaded: LoadedPlugin, trigger: string): Promise<void> {
    const { manifest } = loaded
    const pluginId = manifest.id
    if (this.closed || this.registered.get(pluginId) !== loaded) {
      return Promise.reject(appError(AppErrorCode.Forbidden, 'plugin is not enabled', { pluginId }))
    }
    const pending = this.starting.get(pluginId)
    if (pending) return pending
    if (this.runtime.isRunning(pluginId)) return Promise.resolve()
    const began = performance.now()
    const attempt: Promise<void> = Promise.resolve().then(async () => {
      const cancelled = () => this.starting.get(pluginId) !== attempt || this.closed
      if (cancelled()) throw appError(AppErrorCode.Forbidden, 'activation cancelled', { pluginId })
      const dir = this.pluginDir(pluginId)
      const record = this.store.require(pluginId)
      await this.runtime.start({
        pluginId,
        pluginDir: dir,
        mainPath: this.requireEntry(dir, manifest.main),
        rendererPath: manifest.renderer === undefined ? null : this.requireEntry(dir, manifest.renderer),
        version: manifest.version,
        permissions: record.granted,
        networkDomains: record.networkDomains
      })
      if (cancelled()) {
        await this.runtime.stop(pluginId, 'activation cancelled')
        throw appError(AppErrorCode.Forbidden, 'activation cancelled', { pluginId })
      }
      if (record.lastError !== null) {
        this.store.setRuntimeState(pluginId, { lastError: null }, this.clock.now())
        this.emitChanged()
      }
      this.active.add(pluginId)
      const elapsedMs = performance.now() - began
      this.notifyRuntime(pluginId, manifest)
      try {
        this.options.onActivation?.(pluginId, trigger, elapsedMs, this.active.size)
      } catch (error) {
        this.logger?.warn('plugin activation reporting failed', { pluginId, error: messageOf(error) })
      }
    }).catch(error => {
      if (!this.closed && this.starting.get(pluginId) === attempt) {
        this.releaseHostResources(pluginId)
        this.store.setRuntimeState(pluginId, { lastError: messageOf(error) }, this.clock.now())
        this.emitChanged()
      }
      throw error
    }).finally(() => {
      if (this.starting.get(pluginId) === attempt) this.starting.delete(pluginId)
    })
    this.starting.set(pluginId, attempt)
    return attempt
  }

  private notifyRuntime(pluginId: string, manifest?: PluginManifest): void {
    try {
      this.options.onRuntimeChange?.(pluginId, manifest)
    } catch (error) {
      this.logger?.warn('plugin runtime listener failed', { pluginId, error: messageOf(error) })
    }
  }

  private async stop(pluginId: string, reason?: string): Promise<void> {
    const pending = this.starting.get(pluginId)
    this.starting.delete(pluginId)
    if (this.active.delete(pluginId)) this.notifyRuntime(pluginId)
    this.releaseHostResources(pluginId)
    try {
      await this.runtime.stop(pluginId, reason)
    } catch (error) {
      this.logger?.warn('plugin runtime stop failed', { pluginId, error: messageOf(error) })
    }
    await pending?.catch(() => undefined)
  }

  /** Watches and pending dialogs die with the plugin. */
  private releaseHostResources(pluginId: string): void {
    try {
      this.options.watch?.stopAll(pluginId)
    } catch (error) {
      this.logger?.warn('plugin watch cleanup failed', { pluginId, error: messageOf(error) })
    }
    try {
      this.prompts.cancelAll(pluginId)
    } catch (error) {
      this.logger?.warn('plugin prompt cleanup failed', { pluginId, error: messageOf(error) })
    }
  }

  private loadInstalled(record: PluginRecord): LoadedPlugin {
    const dir = this.pluginDir(record.id)
    if (!existsSync(dir)) {
      throw appError(AppErrorCode.NotFound, `plugin folder ${record.path} is missing`, {
        pluginId: record.id
      })
    }
    const info = lstatSync(dir)
    if (!info.isDirectory() || info.isSymbolicLink()) {
      invalidManifest(`plugin folder ${record.path} must be a real directory`, { pluginId: record.id })
    }
    const loaded = this.loadFromDirectory(dir)
    if (loaded.manifest.id !== record.id) {
      invalidManifest(`manifest id ${loaded.manifest.id} does not match installed id ${record.id}`, {
        pluginId: record.id
      })
    }
    return loaded
  }

  private loadFromDirectory(dir: string): LoadedPlugin {
    const realDir = realpathSync(dir)
    if (!isInside(this.pluginsRoot(), realDir)) {
      invalidManifest('plugin folder escapes the workspace plugins directory')
    }
    const manifestPath = path.join(realDir, MANIFEST_FILE)
    const bytes = readRegularFile(manifestPath, 64 * 1024)
    if (bytes === null) invalidManifest(`${MANIFEST_FILE} is missing or not a regular file`)
    const manifest = parseManifestDocument(bytes.toString('utf8'))
    validateManifestSemantics(manifest)
    this.requireEntry(realDir, manifest.main)
    if (manifest.renderer !== undefined) this.requireEntry(realDir, manifest.renderer)
    return { manifest, contributions: normalizedContributions(manifest) }
  }

  private requireEntry(dir: string, relative: string): string {
    return requirePluginFile(dir, relative, MAX_MAIN_BYTES)
  }

  private pluginDir(pluginId: string): string {
    const dir = path.join(this.pluginsRoot(), pluginId)
    if (!isInside(this.pluginsRoot(), dir)) {
      throw appError(AppErrorCode.PathEscape, `plugin id ${pluginId} escapes the plugins directory`, {
        pluginId
      })
    }
    return dir
  }

  private pluginsRoot(): string {
    return path.join(this.workspace.root, 'plugins')
  }

  private stagingRoot(): string {
    return path.join(this.pluginsRoot(), '.staging')
  }

  private consumeWriteConfirmation(
    pluginId: string,
    scopes: readonly PluginPermission[],
    token: string | undefined,
    confirmedInRenderer = false
  ): void {
    if (token === undefined || token.trim() === '') {
      if (!confirmedInRenderer) {
        throw appError(
          AppErrorCode.UserConfirmationRequired,
          `granting write scopes requires confirmation: ${scopes.join(', ')}`,
          { pluginId, writeScopes: [...scopes] }
        )
      }
      token = this.confirm.issue({
        kind: 'plugin_write',
        projectId: '',
        entityTypes: ['plugin'],
        entityIds: [pluginId]
      })
    }
    this.confirm.consume(token, {
      kind: 'plugin_write',
      projectId: '',
      entityTypes: ['plugin'],
      entityIds: [pluginId]
    })
  }

  /** Creates the token a human confirmation dialog passes back to enable/setGrants. */
  issueWriteConfirmation(pluginId: string): string {
    this.store.require(pluginId)
    return this.confirm.issue({
      kind: 'plugin_write',
      projectId: '',
      entityTypes: ['plugin'],
      entityIds: [pluginId]
    })
  }

  private emitChanged(): void {
    try {
      this.options.onChange?.()
    } catch (error) {
      this.logger?.warn('plugins.changed listener failed', { error: messageOf(error) })
    }
  }
}

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

let suffixCounter = 0
function randomSuffix(): string {
  suffixCounter += 1
  return `${process.pid}-${Date.now().toString(36)}-${suffixCounter}`
}

/** Re-exported so tests and the desktop host share the permission predicate. */
export { isPluginWritePermission }