import { execFile } from 'node:child_process'
import { createHash } from 'node:crypto'
import * as fs from 'node:fs'
import { tmpdir } from 'node:os'
import * as path from 'node:path'
import { promisify } from 'node:util'
import { z } from 'zod'

import type { BackupRemote } from '@researchos/shared'
import type { Objects } from './archive'

const exec = promisify(execFile)
export const remoteSchema = z.strictObject({
  region: z.string().regex(/^[a-z0-9][a-z0-9-]{0,62}$/),
  bucket: z.string().regex(/^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$/),
  prefix: z.string().max(180).regex(/^[A-Za-z0-9_][A-Za-z0-9_/-]*$/),
  profile: z.string().regex(/^[a-zA-Z0-9_][a-zA-Z0-9._-]{0,100}$/),
  endpoint: z.string().max(512).refine(value => {
    if (value === '') return true
    try {
      const u = new URL(value)
      return u.protocol === 'https:' && !u.username && !u.password && !u.search && !u.hash
    } catch { return false }
  })
})
export const backupSchema = z.strictObject({ remote: remoteSchema, recovery: z.string().regex(/^[a-f0-9]{64}$/i) })
export const saveSchema = backupSchema.extend({ days: z.union([z.literal(1), z.literal(7)]).optional() })
export const restoreSchema = backupSchema.extend({ id: z.string().uuid(), target: z.string().min(1).max(4096) })

// Credentials, path-style addressing and retries are managed by the local AWS CLI profile.
// Only ciphertext is passed to the child process. Never return CLI stderr or environment.
export class S3Objects implements Objects {
  private base: string
  private known: Set<string> | undefined
  constructor(private remote: BackupRemote, private signal: AbortSignal) {
    remoteSchema.parse(remote)
    this.base = remote.prefix.replace(/\/+$/, '') + '/'
  }

  private async call(operation: string, args: string[], conditional = false): Promise<string | null> {
    this.signal.throwIfAborted()
    const { profile, region, bucket, endpoint } = this.remote
    try {
      const { stdout } = await exec('aws', [
        '--no-cli-pager', '--no-cli-auto-prompt', '--no-paginate', '--output', 'json',
        '--profile', profile, '--region', region, ...(endpoint ? ['--endpoint-url', endpoint] : []),
        's3api', operation, '--bucket', bucket, ...args
      ], {
        windowsHide: true, shell: false, signal: this.signal, timeout: 120000, maxBuffer: 4 * 1024 * 1024,
        env: { ...process.env, AWS_RETRY_MODE: 'standard', AWS_MAX_ATTEMPTS: '3', AWS_IGNORE_CONFIGURED_ENDPOINT_URLS: 'true' }
      })
      return stdout
    } catch (cause) {
      this.signal.throwIfAborted()
      const err = cause as { code?: string; stderr?: string }
      if (conditional && /\bPreconditionFailed\b/.test(err.stderr ?? '')) return null
      if (err.code === 'ENOENT') throw Error('AWS CLI v2 unavailable')
      throw Error('S3 request failed')
    }
  }

  async *keys(prefix: string): AsyncIterable<string> {
    let token: string | undefined
    do {
      const data = await this.call('list-objects-v2', [
        '--prefix', this.base + prefix, '--max-keys', '500',
        ...(token ? ['--continuation-token', token] : [])
      ])
      const page = z.object({
        Contents: z.array(z.object({ Key: z.string() })).optional(),
        NextContinuationToken: z.string().min(1).optional(), IsTruncated: z.boolean()
      }).parse(JSON.parse(data ?? '{}'))
      for (const { Key } of page.Contents ?? []) if (Key.startsWith(this.base + prefix)) yield Key.slice(this.base.length)
      if (page.IsTruncated && (!page.NextContinuationToken || token === page.NextContinuationToken)) throw Error('Invalid S3 page')
      token = page.IsTruncated ? page.NextContinuationToken : undefined
    } while (token)
  }

  async put(key: string, body: Buffer): Promise<boolean> {
    if (key.includes('/chunks/')) {
      if (!this.known) {
        this.known = new Set()
        for await (const old of this.keys(key.slice(0, key.lastIndexOf('/') + 1))) this.known.add(old)
      }
      if (this.known.has(key)) return false
    }
    const dir = fs.mkdtempSync(path.join(tmpdir(), 'researchos-object-'))
    try {
      const file = path.join(dir, 'encrypted')
      fs.writeFileSync(file, body, { flag: 'wx', mode: 0o600 })
      const hash = createHash('sha256').update(body).digest('base64')
      const result = await this.call('put-object', [
        '--key', this.base + key, '--body', file, '--if-none-match', '*', '--checksum-sha256', hash
      ], true)
      if (result === null) return false
      if (JSON.parse(result).ChecksumSHA256 !== hash && !(await this.get(key, body.length)).equals(body)) {
        throw Error('S3 checksum mismatch')
      }
      return true
    } finally { fs.rmSync(dir, { recursive: true, force: true }) }
  }

  async get(key: string, limit: number): Promise<Buffer> {
    const dir = fs.mkdtempSync(path.join(tmpdir(), 'researchos-object-'))
    try {
      const file = path.join(dir, 'encrypted')
      await this.call('get-object', ['--key', this.base + key, '--range', 'bytes=0-' + limit, file])
      if (fs.statSync(file).size > limit) throw Error('Unexpected object size')
      return fs.readFileSync(file)
    } finally { fs.rmSync(dir, { recursive: true, force: true }) }
  }
}
