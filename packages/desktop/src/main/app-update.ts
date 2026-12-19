import { createHash } from 'node:crypto'
import { link, mkdtemp, open, rm } from 'node:fs/promises'
import { join } from 'node:path'
import type { ReleaseCheck, ReleaseDownload, UpdateAsset } from '@researchos/shared'
import formats from '../../../../scripts/release-assets.json'

const REPO = 'hk9992221/ResearchOS'
const LATEST = `https://api.github.com/repos/${REPO}/releases/latest`
const ALLOWED_HOSTS = new Set(['github.com', 'release-assets.githubusercontent.com', 'objects.githubusercontent.com'])
const MAX_METADATA = 2 * 1024 * 1024
const MAX_PACKAGE = 1024 * 1024 * 1024
type Http = (url: string, init: RequestInit) => Promise<Response>

function empty(status: ReleaseCheck['status']): ReleaseCheck {
  return { status, assets: [] }
}

function parts(value: string): number[] | undefined {
  if (!/^(0|[1-9]\d{0,8})\.(0|[1-9]\d{0,8})\.(0|[1-9]\d{0,8})$/.test(value)) return
  return value.split('.').map(Number)
}

export function selectRelease(data: unknown, current: string, target: string): ReleaseCheck {
  if (!data || typeof data !== 'object' || !('tag_name' in data) || typeof data.tag_name !== 'string' ||
      !('prerelease' in data) || !('draft' in data) || !('assets' in data) || !Array.isArray(data.assets)) {
    return empty('failed')
  }
  const tag = data.tag_name
  if (data.draft !== false || data.prerelease !== false || tag.includes('-')) return empty('unpublished')
  const version = tag.replace(/^v/, '')
  const latest = parts(version)
  const installed = parts(current)
  if (!latest || !installed) return empty('failed')
  const difference = latest.map((part, i) => part - installed[i]!).find(delta => delta !== 0)
  if (difference === undefined || difference < 0) return { ...empty('current'), version }
  const suffixes = Object.hasOwn(formats, target) ? formats[target as keyof typeof formats] : []
  const assets: UpdateAsset[] = []
  for (const suffix of suffixes) {
    const name = `ResearchOS-${version}-${suffix}`
    const file = data.assets.find(entry => entry?.name === name)
    if (file?.state === 'uploaded' && Number.isSafeInteger(file.size) && file.size > 0 &&
        file.size <= MAX_PACKAGE && typeof file.digest === 'string' && /^sha256:[0-9a-f]{64}$/.test(file.digest)) {
      assets.push({ name, size: file.size, digest: file.digest })
    }
  }
  return { status: assets.length ? 'available' : 'unsupported', version, tag, assets }
}

const headers = { 'User-Agent': 'ResearchOS', Accept: 'application/vnd.github+json' }

export async function checkRelease(http: Http, current: string, target: string): Promise<ReleaseCheck> {
  try {
    const response = await http(LATEST, {
      headers, redirect: 'error', signal: AbortSignal.timeout(15_000)
    })
    if (response.status === 404) return empty('unpublished')
    if (response.status === 429 || response.status === 403) return empty('limited')
    if (!response.ok || !response.body) return empty('failed')
    let size = 0
    const chunks: Uint8Array[] = []
    for await (const chunk of response.body as unknown as AsyncIterable<Uint8Array>) {
      size += chunk.byteLength
      if (size > MAX_METADATA) return empty('failed')
      chunks.push(chunk)
    }
    return selectRelease(JSON.parse(Buffer.concat(chunks).toString('utf8')), current, target)
  } catch {
    return empty('failed')
  }
}

async function requestPackage(http: Http, url: string): Promise<Response> {
  const signal = AbortSignal.timeout(15 * 60_000)
  for (let hops = 0; hops <= 4; hops++) {
    const response = await http(url, { redirect: 'manual', signal, headers: { 'User-Agent': 'ResearchOS' } })
    if (response.status === 200 && response.body) return response
    await response.body?.cancel()
    const location = response.headers.get('location')
    if (response.status < 300 || response.status >= 400 || !location) break
    const next = new URL(location, url)
    if (next.protocol !== 'https:' || next.port || next.username || next.password || !ALLOWED_HOSTS.has(next.hostname)) break
    url = next.href
  }
  throw new Error('GitHub download failed')
}

// Resolve the selected name against fresh metadata. The renderer never supplies
// a URL, a path, or a checksum. Publish only complete, verified files.
export async function downloadRelease(
  http: Http, current: string, target: string, name: string, pickFolder: () => Promise<string | null>
): Promise<ReleaseDownload> {
  const release = await checkRelease(http, current, target)
  if (release.status === 'limited' || release.status === 'failed') return { status: release.status }
  const asset = release.assets.find(item => item.name === name)
  if (!asset || !release.tag) return { status: 'changed' }
  let temp: string | undefined
  try {
    const folder = await pickFolder()
    if (!folder) return { status: 'canceled' }
    const path = join(folder, asset.name)
    temp = await mkdtemp(join(folder, '.researchos-'))
    const partial = join(temp, 'download.part')
    const file = await open(partial, 'wx', 0o600)
    try {
      const url = `https://github.com/${REPO}/releases/download/${release.tag}/${asset.name}`
      const response = await requestPackage(http, url)
      const hash = createHash('sha256')
      let size = 0
      for await (const chunk of response.body as unknown as AsyncIterable<Uint8Array>) {
        size += chunk.byteLength
        if (size > asset.size) return { status: 'invalid' }
        hash.update(chunk)
        await file.writeFile(chunk)
      }
      if (size !== asset.size || 'sha256:' + hash.digest('hex') !== asset.digest) return { status: 'invalid' }
      await file.sync()
    } finally {
      await file.close()
    }
    await link(partial, path)
    return { status: 'saved', path }
  } catch (error) {
    return { status: (error as NodeJS.ErrnoException).code === 'EEXIST' ? 'exists' : 'failed' }
  } finally {
    if (temp) await rm(temp, { recursive: true, force: true }).catch(() => undefined)
  }
}
