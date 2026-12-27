import { z } from 'zod'
import {
  HTML_PREFIX,
  rawOffset,
  escapeText,
  documentText,
  embedStyles,
  htmlSource,
  pageParts,
  isUnknownPage,
  redactResources
} from '@researchos/shared'
import { createHash } from 'node:crypto'
import { conflict, invalid } from '../notes/support'

export const viewFields = {
  view: z.enum(['summary', 'outline', 'text', 'css', 'source']).optional(),
  query: z.string().trim().min(1).max(500).optional(),
  block_id: z.string().min(1).max(128).optional(),
  max_chars: z.number().int().min(1).max(4000).optional(),
  cursor: z.string().min(1).max(1024).optional()
}
export const htmlFields = {
  body_html: z.string().min(1).optional(),
  css_text: z.string().optional()
}
export const ideaFields = { description_html: htmlFields.body_html, css_text: htmlFields.css_text }
export const editFields = {
  edits: z
    .array(
      z.strictObject({
        block_id: z.string().min(1).max(128),
        old_string: z.string().min(1),
        new_string: z.string()
      })
    )
    .min(1)
    .max(50)
    .optional(),
  replace: z.boolean().optional(),
  target_format: z.enum(['html', 'markdown']).optional()
}
const read = z.object(viewFields)
type Read = z.infer<typeof read>
const edit = z.object(editFields)
type Edit = z.infer<typeof edit> & { css_text?: string }
// Three summaries leave room for the envelope and cursor even for escaped text.
export const summaryLimit = (limit?: number) => Math.min(limit ?? 3, 3)
export const compactText = (text: string) => Array.from(text.slice(0, 320)).slice(0, 160).join('')
export function projection(value: string, field: string) {
  return htmlSource(value) === null && !isUnknownPage(value)
    ? { [field]: value }
    : {
        [field]: Array.from(documentText(value).slice(0, 480)).slice(0, 240).join(''),
        content_format: 'html',
        is_projection: true
      }
}

export function wantsView(i: Read) {
  return Object.keys(viewFields).some((k) => Object.hasOwn(i, k))
}

export function readDocument(
  input: Read & { project_id: string },
  id: string,
  title: string,
  body: string,
  version: { body_hash: string | null } | { updated_at: string }
) {
  const { query, block_id } = input
  const view = input.view ?? (query || block_id ? 'text' : 'summary')
  if ((query && block_id) || (block_id && view !== 'text') || (query && !['text', 'css'].includes(view))) {
    throw invalid('Choose text with query or block_id, or css with query')
  }
  const source = htmlSource(body)
  const unknown = isUnknownPage(body)
  const meta = { id, title, content_format: source === null && !unknown ? 'markdown' : 'html', ...version }
  const key = createHash('sha256')
    .update(JSON.stringify([input.project_id, id, version, view, query, block_id, input.max_chars]))
    .digest('hex')
  let offset = 0
  if (input.cursor) {
    const [prefix, count, ...extra] = input.cursor.split(':')
    if (extra.length) throw conflict('Invalid cursor')
    if (prefix !== key || !count || !/^\d{1,10}$/.test(count)) throw conflict('Stale document cursor')
    offset = Number(count)
  }
  const paging = (more: boolean) => ({ truncated: more, next_cursor: more ? key + ':' + offset : null })
  if (view === 'source') {
    const text = source ?? body
    if (offset > text.length || (offset && /[\ud800-\udbff]/.test(text[offset - 1]!)))
      throw invalid('Invalid source cursor')
    const max = input.max_chars
    let end = max
      ? offset +
        Array.from(text.slice(offset, offset + max * 2))
          .slice(0, max)
          .join('').length
      : Math.min(text.length, offset + 8192)
    if (end < text.length && /[\ud800-\udbff]/.test(text[end - 1]!)) end--
    const result = text.slice(offset, end)
    offset = end
    return { document: { ...meta, source: result, ...paging(end < text.length) } }
  }
  if (unknown) return { document: { ...meta, blocks: [], ...paging(false), editable: false } }
  const parts =
    source === null
      ? body
          .split(/\r?\n/)
          .map((text) => ({ kind: 'text', row: undefined, text, tag: /^#{1,6}\s/.test(text) ? 'h1' : '' }))
      : pageParts(source)
  const items = parts.filter((p) => p.kind === (view === 'css' ? 'style' : 'text') && p.text.trim())
  let budget = Math.min(
    input.max_chars ?? (query || block_id || view === 'css' ? 800 : 1200),
    view === 'summary' ? 240 : 4000
  )
  const matches = []
  const needle = query?.toLowerCase()
  // A query page fits at most three cells. Start each matching row at the
  // hit, wrap to its labels, and keep IDs tied to the source order.
  function* order() {
    for (let i = 0; i < items.length;) {
      const row = items[i]!.row
      if (!needle || row === undefined) {
        yield i++
        continue
      }
      const start = i
      let first: number | undefined
      while (i < items.length && items[i]!.row === row) {
        if (first === undefined && redactResources(items[i]!.text).toLowerCase().includes(needle)) first = i
        i++
      }
      if (first === undefined) continue
      for (let j = first; j < i; j++) yield j
      for (let j = start; j < first; j++) yield j
    }
  }
  for (const i of order()) {
    const part = items[i]!
    const key = (view === 'css' ? 's' : 'b') + (i + 1)
    if ((block_id && key !== block_id) || (view === 'outline' && !part.tag.startsWith('h'))) continue
    const text = redactResources(part.text)
    const hit = needle ? text.toLowerCase().indexOf(needle) : 0
    if (hit >= 0 || part.row !== undefined) {
      let start = Math.max(0, hit - Math.min(80, Math.floor(budget / 4)))
      if (start && /[\udc00-\udfff]/.test(text[start]!)) start--
      matches.push({
        block_id: key,
        text: text.slice(start),
        editable: source !== null && view === 'text' && text === part.text
      })
    }
  }
  const blocks = []
  let bytes = Buffer.byteLength(JSON.stringify(meta)) + 180
  let position = 0
  for (const item of matches) {
    const size = item.text.length
    if (offset >= position + size) {
      position += size
      continue
    }
    const start = offset - position
    const remaining = (view === 'summary' ? 2048 : 8192) - bytes
    let take = Math.min(budget, query ? Math.max(1, Math.floor(budget / (3 - blocks.length))) : budget)
    const chunk = Array.from(item.text.slice(start, start + take * 2))
    let block = { ...item, text: chunk.slice(0, take).join('') }
    while (take > 0 && Buffer.byteLength(JSON.stringify(block)) + 2 > remaining) {
      take = Math.floor(take / 2)
      block = { ...item, text: chunk.slice(0, take).join('') }
    }
    if (!take) break
    blocks.push(block)
    bytes += Buffer.byteLength(JSON.stringify(block)) + 2
    budget -= Array.from(block.text).length
    offset += block.text.length
    position += size
    if (!budget || offset < position || blocks.length >= (query ? 3 : 20)) break
  }
  const more = offset < matches.reduce((sum, p) => sum + p.text.length, 0)
  if (more && !blocks.length) throw invalid('Cannot fit document page')
  return { document: { ...meta, blocks, ...paging(more) } }
}

export function documentWrite(input: Edit, markdown?: string, html?: string, prior?: string) {
  const count = [markdown, html, input.edits].filter((x) => x !== undefined).length
  if (count > 1 || (input.css_text !== undefined && html === undefined)) throw invalid('Choose one body format')
  if (!count) {
    if (input.replace !== undefined || input.target_format !== undefined) throw invalid('Missing document body')
    return undefined
  }
  if (isUnknownPage(prior ?? '') || isUnknownPage(markdown ?? '') || isUnknownPage(html ?? ''))
    throw invalid('Unsupported document version')
  const current = htmlSource(prior ?? '')
  if (input.edits) {
    if (current === null || input.replace || input.target_format) throw invalid('Edits require an HTML body')
    const blocks = pageParts(current).filter((p) => p.kind === 'text' && p.text.trim())
    const changes = input.edits
      .map(({ block_id, old_string, new_string }) => {
        const part = blocks[Number(block_id.slice(1)) - 1]
        if (!/^b[1-9]\d*$/.test(block_id) || !part) throw conflict('Missing text block')
        if (redactResources(part.text) !== part.text || new_string.includes('\0'))
          throw invalid('Unsupported edit')
        const at = part.text.indexOf(old_string)
        if (at < 0 || part.text.indexOf(old_string, at + 1) >= 0)
          throw conflict('Original text must match exactly once')
        const raw = current.slice(part.start, part.end)
        return {
          start: part.start + rawOffset(raw, at),
          end: part.start + rawOffset(raw, at + old_string.length),
          new_string
        }
      })
      .sort((a, b) => a.start - b.start)
    let result = prior!.slice(0, prior!.length - current.length)
    let cursor = 0
    for (const op of changes) {
      if (op.start < cursor) throw conflict('Overlapping text edits')
      result += current.slice(cursor, op.start) + escapeText(op.new_string)
      cursor = op.end
    }
    return result + current.slice(cursor)
  }
  if (
    prior &&
    (current !== null || html !== undefined) &&
    (!input.replace || (markdown !== undefined && input.target_format !== 'markdown'))
  ) {
    throw conflict('Explicitly confirm full page replacement')
  }
  if (markdown !== undefined) {
    if (htmlSource(markdown) !== null || input.target_format === 'html') throw invalid('Use HTML input')
    return markdown
  }
  if (
    !html?.trim() ||
    html.includes('\0') ||
    input.css_text?.includes('\0') ||
    input.target_format === 'markdown' ||
    htmlSource(html) !== null
  )
    throw invalid('Invalid HTML source')
  try {
    return HTML_PREFIX + (input.css_text ? embedStyles(html, input.css_text) : html)
  } catch {
    throw invalid('Invalid stylesheet')
  }
}
