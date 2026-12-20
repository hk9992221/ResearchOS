import { readFile } from 'node:fs/promises'
import { setTimeout as sleep } from 'node:timers/promises'
import { unzipSync, strFromU8 } from 'fflate'
import { z } from 'zod'
import type { ReadingBlock, ReadingDocument } from '@researchos/shared'

export type ReadingFetch = (url: string, init: RequestInit) => Promise<Response>

const MiB = 1024 * 1024
const MAX_RESULT = 100 * MiB
const api = 'https://mineru.net/api/v4/'
function safeUrl(input: string, upload = false) {
  const url = new URL(input)
  const host = url.hostname
  const storage = /^(?:mineru|mineru-[a-z0-9-]+)\.oss[-.][a-z0-9-]+\.aliyuncs\.com$/u.test(host)
  const download = !upload && (host === 'cdn-mineru.openxlab.org.cn' || host.endsWith('.mineru.net'))
  if (url.protocol !== 'https:' || url.username || url.password || url.port || (!storage && !download)) {
    throw Error('Unrecognized MinerU file host')
  }
  return input
}

async function limited(response: Response, limit: number) {
  if (!response.ok || !response.body) throw Error('MinerU HTTP ' + response.status)
  const reader = response.body.getReader()
  const parts: Uint8Array[] = []
  let size = 0
  for (;;) {
    const { done, value } = await reader.read()
    if (done) break
    size += value.length
    if (size > limit) { await reader.cancel(); throw Error('MinerU result too large') }
    parts.push(value)
  }
  return Buffer.concat(parts)
}

function path(name: string) {
  if (name.length > 512 || name.startsWith('/') || /[\\:\0]/u.test(name) ||
    name.split('/').some(p => p === '..' || p === '.')) throw Error('Invalid archive path')
  return name
}
function words(value: unknown): string {
  if (Array.isArray(value)) return value.map(words).filter(Boolean).join('\n')
  if (value && typeof value === 'object') {
    const row = value as Record<string, unknown>
    return words(row.content ?? row.text)
  }
  return typeof value === 'string' ? value.trim() : ''
}

function imageType(data: Uint8Array): string | undefined {
  const bytes = Buffer.from(data.buffer, data.byteOffset, data.byteLength)
  if (bytes.subarray(0, 8).toString('hex') === '89504e470d0a1a0a') return 'png'
  if (bytes.subarray(0, 3).toString('hex') === 'ffd8ff') return 'jpeg'
  if (bytes.toString('ascii', 0, 4) === 'RIFF' && bytes.toString('ascii', 8, 12) === 'WEBP') return 'webp'
  return undefined
}

function pageRegions(row: Record<string, unknown>, fallbackPage?: number): ReadingBlock['regions'] {
  const regions: ReadingBlock['regions'] = []
  const parts = Array.isArray(row.regions) && row.regions.length ? row.regions : [row]
  if (parts.length > 1000) throw Error('Too many page regions')
  for (const part of parts) {
    if (!part || typeof part !== 'object') continue
    const pageIndex = part.page_idx ?? row.page_idx ?? fallbackPage
    if (!Number.isSafeInteger(pageIndex) || pageIndex < 0 || pageIndex >= 1_000_000) continue
    const box = part.bbox
    const rect = Array.isArray(box) && box.length === 4 && box.every(v => Number.isFinite(v) && v >= 0 && v <= 1000) &&
      box[2] >= box[0] && box[3] >= box[1] ? {
        x:box[0]/1000, y:box[1]/1000, width:(box[2]-box[0])/1000, height:(box[3]-box[1])/1000
      } : undefined
    const angle = part.rotation ?? row.rotation
    const rotation = Number.isSafeInteger(angle) ? ((angle % 360) + 360) % 360 : undefined
    regions.push({ pageNo: pageIndex + 1, rect, rotation })
  }
  return regions
}

export function decodeMinerU(data: Uint8Array, sourceRevision: string): ReadingDocument {
  let bytes = 0, count = 0
  const seen = new Set<string>()
  const assets = unzipSync(data, { filter(info) {
    const file = path(info.name)
    if (++count > 5000) throw Error('Too many MinerU files')
    if (!/(content_list(?:_v2)?\.json|\.(?:jpg|jpeg|png|webp))$/iu.test(file)) return false
    if (seen.has(file)) throw Error('Duplicate MinerU file')
    seen.add(file)
    bytes += info.originalSize
    if (bytes > MAX_RESULT || info.originalSize > 32 * MiB) throw Error('MinerU archive too large')
    return true
  } })
  const names = Object.keys(assets)
  const name = names.find(n => n.endsWith('content_list.json')) ?? names.find(n => n.endsWith('content_list_v2.json'))
  if (!name) throw Error('MinerU content list is missing')
  const dir = name.slice(0, name.lastIndexOf('/') + 1)
  const rows: unknown = JSON.parse(strFromU8(assets[name]!))
  if (!Array.isArray(rows)) throw Error('Invalid MinerU content list')
  const blocks: ReadingBlock[] = []
  let imageBytes = 0
  for (const [index, page] of rows.entries()) {
    for (const raw of Array.isArray(page) ? page : [page]) {
      if (!raw || typeof raw !== 'object') continue
      const row = { ...raw, ...(typeof raw.content === 'object' ? raw.content : {}) }
      const type = String(row.type)
      if (['header','footer','page_number','page_aside','discarded','page_footnote'].includes(type)) continue
      const kind: ReadingBlock['kind'] = row.text_level || type === 'title' ? 'heading' :
        type === 'equation' || type === 'interline_equation' ? 'formula' :
        type === 'image' || type === 'chart' ? 'figure' : type === 'table' ? 'table' :
        type === 'ref_text' || type === 'reference' ? 'reference' : 'text'
      const label = words(row.text ?? row.title_content ?? row.paragraph_content ?? row.list_items ??
        row.equation_content ?? row.image_caption ?? row.table_caption ?? row.chart_caption ?? row.caption)
      const table = kind === 'table' ? words(row.table_body ?? row.html)
        .replace(/<\/t[dh]>/giu, '\t').replace(/<\/tr>/giu, '\n').replace(/<[^>]*>/gu,'').trim() : ''
      const text = [label, table].filter(Boolean).join('\n')
      let image: string | undefined
      const img = row.img_path ?? row.image_source?.path ?? row.img?.path
      if (typeof img === 'string' && img) {
        const rel = path(img.replace(/^\.\//u,''))
        const file = assets[dir + rel] ?? assets[rel]
        const ext = rel.split('.').at(-1)?.toLowerCase()
        if (file && ext && ['png','jpg','jpeg','webp'].includes(ext)) {
          imageBytes += file.length
          if (file.length > 11 * MiB || imageBytes > 64 * MiB) throw Error('MinerU image budget exceeded')
          const mime = imageType(file)
          if (mime !== (ext === 'jpg' ? 'jpeg' : ext)) throw Error('Invalid MinerU image')
          image = 'data:image/' + mime + ';base64,' + Buffer.from(file).toString('base64')
        }
      }
      if (!text && !image) continue
      const regions = pageRegions(row, Array.isArray(page) ? index : undefined)
      const level = row.text_level ?? row.title_level
      blocks.push({ id: 'b' + (blocks.length + 1), kind, text, ...(image ? { image } : {}), regions,
        ...(kind === 'heading' && Number.isInteger(level) && level >= 1 && level <= 6 ? { level } : {}) })
      if (blocks.length > 100_000 || text.length > 1_000_000) throw Error('MinerU text budget exceeded')
    }
  }
  if (!blocks.length) throw Error('MinerU returned no readable blocks')
  return { version: 1, parser:'mineru-v4/vlm', sourceRevision, blocks }
}

export async function parseMinerU(input: {
  file: string; revision: string; token: string; signal: AbortSignal; request: ReadingFetch; batch?: string
  update: (batch: string, percent: number) => void | Promise<void>
}): Promise<ReadingDocument> {
  const { file, revision, token, signal, request, update } = input
  async function send(url: string, options: RequestInit) {
    signal.throwIfAborted()
    try {
      return await request(url, { ...options, redirect:'error', signal:AbortSignal.any([signal,AbortSignal.timeout(120_000)]) })
    } catch {
      signal.throwIfAborted()
      throw Error('MinerU connection failed')
    }
  }
  async function query(endpoint: string, body?: unknown) {
    const res = await send(api + endpoint, { method:body ? 'POST' : 'GET',
      headers:{ Authorization:'Bearer ' + token, 'Content-Type':'application/json' },
      ...(body ? { body:JSON.stringify(body) } : {}) })
    const value = JSON.parse((await limited(res, MiB)).toString('utf8'))
    if (value.code !== 0 && value.code !== '0') {
      const code = String(value.code)
      if (!/^(?:A\d{4}|-?\d{1,8})$/u.test(code)) throw Error('Invalid MinerU response')
      throw Error('MinerU error ' + code)
    }
    return value.data
  }
  let batch = input.batch
  if (!batch) {
    const grant = z.object({ batch_id:z.string().min(1).max(128), file_urls:z.array(z.string()).length(1) })
      .parse(await query('file-urls/batch', { files:[{ name:'paper.pdf', data_id:revision }], model_version:'vlm',
        enable_formula:true, enable_table:true }))
    const response = await send(safeUrl(grant.file_urls[0]!,true), { method:'PUT', body:await readFile(file,{signal}) })
    if (!response.ok) throw Error('MinerU upload failed ' + response.status)
    batch = grant.batch_id
    await update(batch, 10)
  }
  for (let tries = 0; tries < 450; tries++) {
    const result = await query('extract-results/batch/' + encodeURIComponent(batch))
    const item = result?.extract_result?.[0]
    if (item?.state === 'failed') throw Error('MinerU parsing failed')
    if (item?.state === 'done') {
      const zip = await limited(await send(safeUrl(item.full_zip_url), { method:'GET' }), MAX_RESULT)
      signal.throwIfAborted()
      return decodeMinerU(zip, revision)
    }
    const progress = item?.extract_progress
    if (progress?.total_pages > 0 && progress.extracted_pages >= 0) {
      await update(batch, 10 + Math.min(85, Math.round(85 * progress.extracted_pages / progress.total_pages)))
    }
    await sleep(4000, undefined, {signal})
  }
  throw Error('MinerU timed out')
}
