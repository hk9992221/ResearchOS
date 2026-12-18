import { createCipheriv, createDecipheriv, createHash, createHmac, randomBytes, randomUUID } from 'node:crypto'
import * as fs from 'node:fs'
import { tmpdir } from 'node:os'
import * as path from 'node:path'
import { z } from 'zod'

import type { BackupPoint } from '@researchos/shared'
import { TARGET_VERSIONS } from '../../db/bands'
import type { WorkspaceManager } from '../../workspace'
import { capture, managed, prepareCopy, requireSpace, verifyWorkspace } from './capture'

export interface Objects {
  keys(prefix: string): AsyncIterable<string>
  // Must use create-only semantics. Return false only for a preexisting key.
  put(key: string, body: Buffer): Promise<boolean>
  get(key: string, limit: number): Promise<Buffer>
}

const chunkSize = 8 * 1024 * 1024
const maxIndex = 32 * 1024 * 1024
const digest = z.string().regex(/^[a-f0-9]{64}$/)
const count = z.number().int().nonnegative().max(2 ** 42)
const indexSchema = z.strictObject({
  format: z.literal(1), id: z.string().uuid(), workspace: digest,
  appVersion: z.string().max(128), created: z.string().datetime(),
  global: count, project: count, excluded: z.array(z.string()),
  entries: z.array(z.strictObject({
    name: z.string(), size: count, sha: digest, chunks: z.array(digest)
  })).min(2).max(250000)
})
type Index = z.infer<typeof indexSchema>
const sha = (data: Buffer): string => createHash('sha256').update(data).digest('hex')
const encode = (value: unknown): Buffer => Buffer.from(JSON.stringify(value))

function point(index: Index): BackupPoint {
  const { workspace, id, created, appVersion, entries } = index
  const paths = new Set<string>()
  let bytes = 0
  for (const item of entries) {
    const key = managed(item.name).normalize('NFC').toLowerCase()
    bytes += item.size
    if (paths.has(key) || item.chunks.length !== Math.ceil(item.size / chunkSize) || bytes > 2 ** 42) {
      throw Error('Invalid backup inventory')
    }
    paths.add(key)
  }
  if (!paths.has('global.db') || !paths.has('.researchos')) throw Error('Incomplete backup')
  return { id, workspace, created, appVersion, bytes, files: entries.length,
    compatible: index.global <= TARGET_VERSIONS.global && index.project <= TARGET_VERSIONS.project }
}

function within(root: string, file: string): boolean {
  const relative = path.relative(root, file)
  return !path.isAbsolute(relative) && relative !== '..' && !relative.startsWith('..' + path.sep)
}

export class BackupArchive {
  private key: Buffer
  private mac: Buffer
  private prefix: string
  constructor(private store: Objects, recovery: string, private signal: AbortSignal,
    private progress: (done: number, total: number) => void = () => {}) {
    if (!/^[a-f0-9]{64}$/i.test(recovery)) throw Error('Invalid recovery key')
    const derive = (label: string): Buffer => createHmac('sha256', Buffer.from(recovery, 'hex')).update('ResearchOS/v1/' + label).digest()
    this.key = derive('encryption')
    this.mac = derive('object-ids')
    this.prefix = 'v1/' + derive('vault').toString('hex') + '/'
  }

  private keyed(data: string | Buffer): string {
    return createHmac('sha256', this.mac).update(data).digest('hex')
  }

  private seal(name: string, data: Buffer): Buffer {
    const iv = randomBytes(12)
    const cipher = createCipheriv('aes-256-gcm', this.key, iv)
    cipher.setAAD(Buffer.from(name))
    return Buffer.concat([iv, cipher.update(data), cipher.final(), cipher.getAuthTag()])
  }

  private async read(name: string, limit: number): Promise<Buffer> {
    this.signal.throwIfAborted()
    const blob = await this.store.get(this.prefix + name, limit + 28)
    if (blob.length < 28 || blob.length > limit + 28) throw Error('Invalid object size')
    const cipher = createDecipheriv('aes-256-gcm', this.key, blob.subarray(0, 12))
    cipher.setAAD(Buffer.from(name))
    cipher.setAuthTag(blob.subarray(-16))
    return Buffer.concat([cipher.update(blob.subarray(12, -16)), cipher.final()])
  }

  private async publish(name: string, data: Buffer): Promise<void> {
    this.signal.throwIfAborted()
    const added = await this.store.put(this.prefix + name, this.seal(name, data))
    if (!added && !(await this.read(name, data.length)).equals(data)) throw Error('Conflicting backup object')
  }

  async save(manager: WorkspaceManager, appVersion: string): Promise<BackupPoint> {
    this.signal.throwIfAborted()
    const temp = fs.mkdtempSync(path.join(tmpdir(), 'researchos-backup-'))
    try {
      const files = capture(manager, temp)
      prepareCopy(temp, files)
      const id = randomUUID()
      const index: Index = {
        format: 1, id, created: new Date().toISOString(), appVersion, ...TARGET_VERSIONS,
        workspace: this.keyed('workspace/' + manager.root + '/' + sha(fs.readFileSync(path.join(temp, '.researchos')))),
        excluded: ['external-files', 'exports', 'device-settings', 'credentials', 'plugin-data', 'active-jobs'],
        entries: []
      }
      const total = files.reduce((n, file) => n + fs.statSync(path.join(temp, file)).size, 0)
      let done = 0
      this.progress(done, total)
      const visited = new Set<string>()
      for (const name of files) {
        this.signal.throwIfAborted()
        const file = path.join(temp, name)
        const size = fs.statSync(file).size
        const fd = fs.openSync(file, 'r')
        const hash = createHash('sha256')
        const chunks: string[] = []
        try {
          for (let pos = 0; pos < size; pos += chunkSize) {
            const data = Buffer.allocUnsafe(Math.min(chunkSize, size - pos))
            if (fs.readSync(fd, data) !== data.length) throw Error('Short read')
            hash.update(data)
            const key = this.keyed(data)
            chunks.push(key)
            if (!visited.has(key)) {
              await this.publish('chunks/' + key, data)
              visited.add(key)
            }
            this.progress(done += data.length, total)
          }
        } finally { fs.closeSync(fd) }
        index.entries.push({ name, size, sha: hash.digest('hex'), chunks })
      }
      const summary = point(indexSchema.parse(index))
      const manifest = encode(index)
      if (manifest.length > maxIndex) throw Error('Manifest too large')
      await this.publish('index/' + id, manifest)
      if (!(await this.read('index/' + id, maxIndex)).equals(manifest)) throw Error('Manifest verification failed')
      await this.publish('ready/' + id, Buffer.from(sha(manifest)))
      return summary
    } finally { fs.rmSync(temp, { recursive: true, force: true }) }
  }

  private async index(id: string): Promise<Index> {
    z.string().uuid().parse(id)
    const marker = await this.read('ready/' + id, 64)
    const data = await this.read('index/' + id, maxIndex)
    if (marker.toString() !== sha(data)) throw Error('Invalid backup marker')
    const index = indexSchema.parse(JSON.parse(data.toString()))
    if (index.id !== id) throw Error('Invalid snapshot ID')
    return index
  }

  async list(): Promise<BackupPoint[]> {
    const prefix = this.prefix + 'ready/'
    const items: BackupPoint[] = []
    let rejected = 0
    for await (const key of this.store.keys(prefix)) {
      this.signal.throwIfAborted()
      if (!key.startsWith(prefix)) continue
      try { items.push(point(await this.index(key.slice(prefix.length)))) }
      catch { this.signal.throwIfAborted(); rejected++ }
    }
    if (rejected && !items.length) throw Error('No verified restore point')
    return items.sort((a, b) => b.created.localeCompare(a.created))
  }

  async restore(id: string, target: string, active?: string): Promise<string> {
    if (!path.isAbsolute(target) || !fs.lstatSync(target).isDirectory()) throw Error('Choose an empty directory')
    const parent = fs.realpathSync(target)
    if (path.relative(parent, path.resolve(target)) || fs.readdirSync(parent).length ||
        (active && (within(active, parent) || within(parent, active)))) throw Error('Choose a separate empty directory')
    const index = await this.index(id)
    const info = point(index)
    if (!info.compatible) throw Error('Newer application required')
    requireSpace(parent, info.bytes * 2)
    const temp = fs.mkdtempSync(path.join(parent, '.restoring-'))
    const root = path.join(parent, 'ResearchOS-' + id)
    try {
      let done = 0
      this.progress(0, info.bytes)
      for (const item of index.entries) {
        this.signal.throwIfAborted()
        const file = path.join(temp, managed(item.name))
        fs.mkdirSync(path.dirname(file), { recursive: true })
        if (path.relative(temp, fs.realpathSync(path.dirname(file))) !== path.dirname(path.normalize(item.name)).replace(/^\.$/, '')) {
          throw Error('Unsafe restore path')
        }
        const fd = fs.openSync(file, 'wx', 0o600)
        const hash = createHash('sha256')
        let size = 0
        try {
          for (const key of item.chunks) {
            const data = await this.read('chunks/' + key, chunkSize)
            if (this.keyed(data) !== key || data.length !== Math.min(chunkSize, item.size - size)) {
              throw Error('Invalid backup chunk')
            }
            hash.update(data)
            fs.writeFileSync(fd, data)
            size += data.length
            this.progress(done += data.length, info.bytes)
          }
        } finally { fs.closeSync(fd) }
        if (size !== item.size || hash.digest('hex') !== item.sha) throw Error('File verification failed')
      }
      this.signal.throwIfAborted()
      prepareCopy(temp, index.entries.map(e => e.name))
      for (const { name } of index.entries) {
        if (!/^projects\/[^/]+\/project\.db$/.test(name)) continue
        for (const dir of ['notes', 'attachments']) fs.mkdirSync(path.join(temp, path.dirname(name), dir), { recursive: true })
      }
      fs.mkdirSync(path.join(temp, 'library', 'papers'), { recursive: true })
      fs.mkdirSync(path.join(temp, 'projects'), { recursive: true })
      verifyWorkspace(temp)
      if (fs.readdirSync(parent).length !== 1 || fs.existsSync(root)) throw Error('Restore destination changed')
      fs.renameSync(temp, root)
      return root
    } finally { if (fs.existsSync(temp)) fs.rmSync(temp, { recursive: true, force: true }) }
  }
}
