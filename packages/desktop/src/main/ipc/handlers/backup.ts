import { createHash, randomUUID } from 'node:crypto'
import { existsSync, readFileSync, renameSync, unlinkSync, writeFileSync } from 'node:fs'
import { AppError, AppErrorCode, type BackupRequest } from '@researchos/shared'
import { KeyringSecretStore, type SecretStore } from '@researchos/core/modules/ai/secrets'
import type { BackupOperations } from '@researchos/core/modules/backup/mcp'
import { BackupArchive } from '@researchos/core/modules/backup/archive'
import { backupSchema, restoreSchema, saveSchema, S3Objects } from '@researchos/core/modules/backup/s3'
import type { WorkspaceManager } from '@researchos/core/workspace/index'
import { noPayloadValidator, type CommandRouter } from '../router'

interface Dependencies {
  bind?(operations: BackupOperations): void
  manager(): WorkspaceManager | null
  config: string
  version: string
  secrets?: SecretStore
  flush(id: string): Promise<boolean>
}

interface Schedule { days: number; last: string; ref: string; credentials?: string }

export function registerBackupHandlers(router: CommandRouter, deps: Dependencies): () => void {
  const secrets = deps.secrets ?? new KeyringSecretStore('researchos.backup')
  let active: AbortController | null = null
  let owner: WorkspaceManager | null = null
  let done = 0, total = 0
  const epochs = new Map<string, number>()
  const retries = new Map<string, number>()
  const failures = new Set<string>()

  function location(manager: WorkspaceManager) {
    const ref = createHash('sha256').update(manager.root).update(readFileSync(manager.paths.abs('.researchos'))).digest('hex')
    return { file: deps.config + '.backup-' + ref, ref: 'backup.' + ref }
  }

  function schedule(manager: WorkspaceManager | null): Schedule | null {
    if (!manager?.isOpen) return null
    try {
      const { file, ref } = location(manager)
      if (!existsSync(file)) return null
      const data = JSON.parse(readFileSync(file, 'utf8')) as Schedule
      if (data.ref === ref && [1,7].includes(data.days) && Number.isFinite(Date.parse(data.last)) &&
          (data.credentials === undefined || (data.credentials.startsWith(ref + '.') && /^[a-f0-9-]{36}$/.test(data.credentials.slice(ref.length + 1))))) return data
      failures.add(ref)
    } catch { try { failures.add(location(manager).ref) } catch { /* workspace inaccessible */ } }
    return null
  }

  function credentialRef(plan: Schedule): string { return plan.credentials ?? plan.ref }

  function matches(manager: WorkspaceManager, plan: Schedule): boolean {
    const current = schedule(manager)
    return !!current && current.ref === plan.ref && current.days === plan.days && current.last === plan.last && credentialRef(current) === credentialRef(plan)
  }

  function epoch(ref: string): number { return epochs.get(ref) ?? 0 }

  function record(manager: WorkspaceManager, days: number, last: string, credentials?: string): void {
    const { file, ref } = location(manager)
    const temp = file + '.' + randomUUID()
    try {
      writeFileSync(temp, JSON.stringify({ days, last, ref, credentials }), { mode: 0o600, flag: 'wx' })
      renameSync(temp, file)
    } finally { if (existsSync(temp)) unlinkSync(temp) }
    retries.delete(ref)
    failures.delete(ref)
  }

  async function run<T>(request: BackupRequest, task: (archive: BackupArchive) => Promise<T>): Promise<T> {
    if (active) throw new AppError(AppErrorCode.InvalidArgument, 'Backup busy')
    const operation = new AbortController()
    active = operation
    owner = deps.manager()
    done = total = 0
    try {
      const objects = new S3Objects(request.remote, operation.signal)
      const archive = new BackupArchive(objects, request.recovery, operation.signal, (n, size) => { done = n; total = size })
      return await task(archive)
    } catch (cause) {
      const text = cause instanceof Error ? cause.message : ''
      const message = /^(?:AWS CLI v2 unavailable|S3 request failed|Workspace busy|Unsaved changes|No verified restore point|Choose a separate empty directory|Choose an empty directory|Insufficient free space|Newer application required|Missing or changed managed content|Backup saved without schedule)$/.test(text)
        ? text : 'Backup verification failed'
      throw new AppError(AppErrorCode.InvalidArgument, operation.signal.aborted ? 'Backup cancelled' : message)
    } finally { active = null; owner = null }
  }

  async function save(request: BackupRequest & { days?: number }, manager: WorkspaceManager | null, plan?: Schedule) {
    return run(request, async archive => {
      if (!manager?.isOpen || manager.workspaceLock.isHeld) throw Error('Workspace busy')
      const { ref } = location(manager)
      const generation = epoch(ref)
      const current = () => manager === deps.manager() && manager.isOpen &&
        location(manager).ref === ref && epoch(ref) === generation && !active?.signal.aborted && (!plan || matches(manager, plan))
      if (!await deps.flush(randomUUID())) throw Error('Unsaved changes')
      if (!current()) throw Error('Workspace busy')
      const point = await archive.save(manager, deps.version)
      if (request.days) {
        if (!current()) throw Error('Backup saved without schedule')
        if (plan) {
          try { record(manager, request.days, point.created, plan.credentials) }
          catch { throw Error('Backup saved without schedule') }
        } else {
          const credentials = ref + '.' + randomUUID()
          const previous = schedule(manager)
          try {
            await secrets.set(credentials, JSON.stringify(backupSchema.parse({ remote: request.remote, recovery: request.recovery })))
            if (!current()) throw Error('Backup saved without schedule')
            record(manager, request.days, point.created, credentials)
          } catch {
            try { await secrets.delete(credentials) } catch { /* leave prior schedule intact */ }
            throw Error('Backup saved without schedule')
          }
          if (previous) {
            try { await secrets.delete(credentialRef(previous)) } catch { /* prior credential cannot schedule a backup */ }
          }
        }
      }
      return point
    })
  }

  const operations = {
    save: request => save(request, deps.manager()),
    list: request => run(request, archive => archive.list()),
    restore: request => run(request, async archive => ({
      root: await archive.restore(request.id, request.target, deps.manager()?.root)
    })),
    cancel: () => { if (deps.manager() === owner) active?.abort() },
    status: () => {
      const manager = deps.manager()
      const plan = schedule(manager)
      let failed = false
      try { failed = !!manager?.isOpen && failures.has(location(manager).ref) } catch { failed = true }
      const visible = !active || owner === manager
      return { running: !!active && visible, done: visible ? done : 0, total: visible ? total : 0, days: plan?.days ?? 0, last: plan?.last, failed }
    },
    disable: async () => {
      const manager = deps.manager()
      if (!manager) return
      const { file, ref } = location(manager)
      const plan = schedule(manager)
      epochs.set(ref, epoch(ref) + 1)
      if (existsSync(file)) unlinkSync(file)
      try { await secrets.delete(plan ? credentialRef(plan) : ref) }
      catch { throw new AppError(AppErrorCode.InvalidArgument, 'Schedule stopped. Keyring unavailable') }
      failures.delete(ref)
      retries.delete(ref)
    },
    scheduled: async () => {
      const manager = deps.manager()
      const plan = schedule(manager)
      if (manager && plan) {
        try {
          const raw = await secrets.get(credentialRef(plan))
          if (raw && manager === deps.manager() && manager.isOpen && matches(manager, plan)) {
            return backupSchema.parse(JSON.parse(raw))
          }
        } catch { /* never include keyring errors or submitted credentials in the response */ }
      }
      throw new AppError(AppErrorCode.InvalidArgument, '没有可用的计划凭据，请通过标准输入提供 remote 和 recovery')
    }
  } satisfies BackupOperations
  deps.bind?.(operations)
  router.registerHandler('backup.save', saveSchema, operations.save)
  router.registerHandler('backup.list', backupSchema, operations.list)
  router.registerHandler('backup.restore', restoreSchema, operations.restore)
  router.registerHandler('backup.cancel', noPayloadValidator, operations.cancel)
  router.registerHandler('backup.status', noPayloadValidator, operations.status)
  router.registerHandler('backup.disable', noPayloadValidator, operations.disable)

  const tick = async (): Promise<void> => {
    if (active) return
    const manager = deps.manager()
    const plan = schedule(manager)
    if (!manager || !plan || Date.now() < Date.parse(plan.last) + plan.days * 86400000 || Date.now() < (retries.get(plan.ref) ?? 0)) return
    const generation = epoch(plan.ref)
    retries.set(plan.ref, Date.now() + 3600000)
    const current = () => manager === deps.manager() && epoch(plan.ref) === generation && matches(manager, plan)
    try {
      const request = backupSchema.parse(JSON.parse(await secrets.get(credentialRef(plan)) ?? 'null'))
      if (active || !current()) return
      await save({ ...request, days: plan.days }, manager, plan)
    } catch { if (current()) failures.add(plan.ref) }
  }
  const timer = setInterval(() => { void tick() }, 60000)
  timer.unref()
  return () => { clearInterval(timer); active?.abort() }
}
