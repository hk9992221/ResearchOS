import { createHash } from 'node:crypto'
import { open, realpath } from 'node:fs/promises'
import * as path from 'node:path'
import type { RunSeries, ScanPlan, SeriesRequest } from '@researchos/shared'
import { invalidInput } from './errors'
import { parseCsvRecords } from './metadata'

/** Read logical CSV rows in bounded batches, preserving quoted line breaks. */
export async function parseSeries(text: string, delimiter: string, x?: string, y?: string, signal?: AbortSignal): Promise<Omit<RunSeries, 'sha256'>> {
  signal?.throwIfAborted()
  const points: RunSeries['points'] = []
  let columns: string[] = [], xi = -1, yi = -1
  let quoted = false, start = 0, part = 0, gaps = 0, last = -Infinity, rows = 0
  for (let i = 0; i <= text.length; i++) {
    const c = text[i]
    if (c === '"') {
      if (quoted && text[i + 1] === '"') { i++; continue }
      quoted = !quoted
    }
    if (quoted || (c !== '\r' && c !== '\n' && i !== text.length)) continue
    const line = text.slice(start, i)
    if (c === '\r' && text[i + 1] === '\n') i++
    start = i + 1
    if (!line.trim() && c === undefined) break
    const row = parseCsvRecords(line, delimiter)[0] ?? []
    if (!columns.length) {
      columns = row.map(s => s.trim())
      if (!columns.length || new Set(columns).size !== columns.length || columns.some(s => !s)) throw invalidInput('Invalid header')
      if (x === undefined || y === undefined) return { points, columns, gaps }
      xi = columns.indexOf(x)
      yi = columns.indexOf(y)
      if (xi < 0 || yi < 0 || xi === yi) throw invalidInput('Invalid columns')
      continue
    }
    if (++rows % 4096 === 0) {
      await new Promise<void>(resolve => setImmediate(resolve))
      signal?.throwIfAborted()
    }
    if (rows > 1_000_000) throw invalidInput('Too many rows')
    const a = row[xi]?.trim(), b = row[yi]?.trim()
    if (!a || !b || !Number.isFinite(Number(a)) || !Number.isFinite(Number(b))) {
      gaps++; part++; last = -Infinity
      continue
    }
    if (Number(a) <= last) part++
    last = Number(a)
    points.push([last, Number(b), part])
  }
  if (quoted || !columns.length) throw invalidInput('Invalid CSV')
  return { columns, points, gaps }
}

export async function readSeries(plan: ScanPlan, request: SeriesRequest, signal?: AbortSignal): Promise<RunSeries> {
  signal?.throwIfAborted()
  const file = plan.entries.find(e => e.path === request.file)
  if (!file || !file.contentEligible || file.kind !== 'data' || file.exclusionReason ||
      !file.sha256 || file.size > 32 * 1024 * 1024 || !/\.(csv|tsv)$/i.test(file.path)) throw invalidInput('File unavailable')
  const root = await realpath(plan.root)
  const filename = await realpath(path.join(root, file.path))
  const relative = path.relative(root, filename)
  if (relative.startsWith('..') || path.isAbsolute(relative)) throw invalidInput('Invalid series path')
  const handle = await open(filename, 'r')
  try {
    const before = await handle.stat()
    if (!before.isFile() || before.size !== file.size) throw invalidInput('File changed')
    const buffer = Buffer.alloc(file.size)
    let offset = 0
    while (offset < file.size) {
      signal?.throwIfAborted()
      const { bytesRead } = await handle.read(buffer, offset, Math.min(1024 * 1024, file.size - offset), offset)
      if (!bytesRead) throw invalidInput('File changed')
      offset += bytesRead
    }
    const after = await handle.stat()
    const sha256 = createHash('sha256').update(buffer).digest('hex')
    if (after.size !== before.size || before.mtimeMs !== after.mtimeMs || file.sha256 !== sha256 ||
        (request.sha256 && request.sha256 !== sha256)) throw invalidInput('File changed')
    return { sha256, ...await parseSeries(buffer.toString('utf8'), /\.tsv$/i.test(filename) ? '\t' : ',', request.x, request.y, signal) }
  } finally {
    await handle.close()
  }
}
