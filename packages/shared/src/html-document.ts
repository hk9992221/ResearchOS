/** A v1 marker is part of the saved body and follows any note frontmatter. */
export const HTML_PREFIX = '<!-- researchos:html:v1 -->\n'
export function htmlSource(body: string): string | null {
  const prefix = /^<!-- researchos:html:v1 -->\r?\n/.exec(body)
  return prefix ? body.slice(prefix[0].length) : null
}

export function isUnknownPage(body: string): boolean {
  return /^<!-- researchos:html:v\d+ -->\r?\n/.test(body) && htmlSource(body) === null
}

export function importPage(text: string): string | null {
  const wrapped = /^\s*```html[ \t]*\r?\n([\s\S]*)\r?\n```\s*$/i.exec(text)
  const source = wrapped?.[1] ?? text
  if (wrapped && /^```[ \t]*$/m.test(source)) return null
  return /^\s*(?:<!doctype\s+html[^>]*>\s*)?<html(?:\s|>)/i.test(source) && /<\/html\s*>\s*$/i.test(source)
    ? source
    : null
}

export function escapeText(s: string): string {
  return s.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;')
}

const entities: Record<string, string> = {
  amp: '&',
  quot: '"',
  gt: '>',
  lt: '<',
  apos: "'",
  nbsp: '\u00a0',
  mdash: '—',
  ndash: '–',
  copy: '©',
  reg: '®',
  times: '×',
  hellip: '…',
  plusmn: '±',
  le: '≤',
  ge: '≥'
}
const entity = /&(#(?:[xX][\da-fA-F]+|\d+)|[a-zA-Z]\w*);/g
export function decodeText(s: string): string {
  return s.replace(entity, (all, name: string) => {
    if (name[0] !== '#') return Object.hasOwn(entities, name) ? entities[name]! : all
    const n = Number(name.slice(1).replace(/^x/i, '0x'))
    return n > 0 && n <= 0x10ffff && !(n >= 0xd800 && n <= 0xdfff) ? String.fromCodePoint(n) : all
  })
}

export interface PagePart {
  kind: 'tag' | 'text' | 'style' | 'blocked'
  start: number
  end: number
  tag: string
  text: string
  closing?: boolean
  row?: number
  media?: string
}

function tagEnd(source: string, start: number): number {
  let quote = ''
  for (let i = start; i < source.length; i++) {
    const c = source[i]!
    if (quote) {
      if (quote === c) quote = ''
    } else if (c === "'" || c === '"') quote = c
    else if (c === '>') return i + 1
  }
  return source.length
}

// Lexical spans only. Never use these tokens as trusted HTML. The renderer
// constructs a separate allowlisted DOM and never serializes it back to disk.
export function pageParts(source: string): PagePart[] {
  const parts: PagePart[] = []
  let at = 0,
    head = false,
    current = ''
  let row: number | undefined
  const startTag = /<(\/?)([a-zA-Z][^\s/>]*)(?=[\s/>])/y
  while (at < source.length) {
    const start = at
    if (parts.length >= 120_000) throw new RangeError('Page is too complex')
    if (source.startsWith('<!--', at)) {
      const end = source.indexOf('-->', at + 4)
      at = end < 0 ? source.length : end + 3
      continue
    }
    if (source.startsWith('<!', at) || source.startsWith('<?', at)) {
      at = tagEnd(source, at + 2)
      continue
    }
    startTag.lastIndex = at
    const match = startTag.exec(source)
    if (!match) {
      at = source.indexOf('<', start + 1)
      if (at < 0) at = source.length
      if (!head)
        parts.push({
          kind: 'text',
          start,
          end: at,
          tag: current,
          row,
          text: decodeText(source.slice(start, at))
        })
      continue
    }
    const tag = match[2]!.toLowerCase()
    const closing = !!match[1]
    at = tagEnd(source, startTag.lastIndex)
    if (tag === 'tr') row = closing ? undefined : start
    if (tag === 'head') head = !closing
    if (tag === 'body') head = false
    if (tag === 'plaintext' && !closing) break
    if (
      !closing &&
      /^(style|title|script|iframe|object|svg|math|noscript|textarea|template|xmp|canvas|noembed|noframes)$/.test(
        tag
      )
    ) {
      const media = tag === 'style' ? tagAttributes(source.slice(start, at)).get('media') : undefined
      const close = new RegExp('</' + tag + '\\s*>', 'ig')
      close.lastIndex = at
      const end = close.exec(source)
      const text = source.slice(at, end?.index ?? source.length)
      at = end ? close.lastIndex : source.length
      if (tag !== 'title')
        parts.push({ kind: tag === 'style' ? 'style' : 'blocked', start, end: at, tag, text, media })
      continue
    }
    if (/^h[1-6]$/.test(tag)) current = closing ? '' : tag
    if (!head || tag === 'head' || tag === 'link') {
      parts.push({ kind: 'tag', start, end: at, tag, closing, text: source.slice(start, at) })
    }
  }
  return parts
}

export function redactResources(value: string): string {
  return value.replace(/data:[^\s,()'"]*,[^\s<>()'"]*|[a-z0-9+/]{256,}={0,2}/gi, '[resource]')
}

export function documentText(body: string): string {
  const source = htmlSource(body)
  if (source === null) return isUnknownPage(body) ? '' : body
  try {
    return pageParts(source)
      .filter((p) => p.kind === 'text' && p.text.trim())
      .map((p) => redactResources(p.text.trim()))
      .join('\n')
  } catch {
    return ''
  }
}

// Map a decoded offset back to the original spelling of character references.
export function rawOffset(raw: string, offset: number): number {
  let pos = offset
  for (const match of raw.matchAll(entity)) {
    if (match.index! >= pos) break
    pos += match[0].length - decodeText(match[0]).length
  }
  return pos
}
export function changeText(source: string, part: PagePart, next: string): string {
  const raw = source.slice(part.start, part.end)
  const old = part.text
  if (part.kind !== 'text' || decodeText(raw) !== old) throw new Error('Stale text')
  if (old === next) return source
  let left = 0,
    right = 0
  while (left < old.length && old[left] === next[left]) left++
  if (left && /[\uD800-\uDBFF]/.test(old[left - 1]!)) left--
  while (right < Math.min(next.length, old.length) - left && old.at(-right - 1) === next.at(-right - 1)) right++
  if (right && /[\uDC00-\uDFFF]/.test(old.at(-right)!)) right--
  return (
    source.slice(0, part.start + rawOffset(raw, left)) +
    escapeText(next.slice(left, next.length - right)) +
    source.slice(part.start + rawOffset(raw, old.length - right))
  )
}

export function htmlAttribute(text: string): string {
  return escapeText(text).replaceAll('"', '&quot;')
}

export function htmlQuote(quote: string, link: string, label: string): string {
  return (
    '<blockquote>' +
    escapeText(quote).replace(/\r?\n/g, '<br>') +
    '</blockquote>\n<a href="' +
    htmlAttribute(link) +
    '">' +
    escapeText(label) +
    '</a>'
  )
}

function tagAttributes(tag: string) {
  const attrs = new Map<string, string>()
  for (const m of tag.matchAll(/\s+([^\s=/>]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/g)) {
    attrs.set(m[1]!.toLowerCase(), decodeText(m[2] ?? m[3] ?? m[4] ?? ''))
  }
  return attrs
}

export function pageLinks(body: string): string[] {
  const source = htmlSource(body)
  if (source === null) return []
  const links = new Set<string>()
  try {
    for (const token of pageParts(source)) {
      if (token.tag !== 'a' || token.closing) continue
      const href = tagAttributes(token.text).get('href')
      if (href?.startsWith('ros://')) links.add(href)
    }
  } catch {
    return []
  }
  return [...links]
}

function styleLink(tag: string) {
  const attrs = tagAttributes(tag)
  if (!attrs.get('rel')?.toLowerCase().split(/\s+/).includes('stylesheet')) return null
  const href = attrs.get('href')?.split(/[?#]/)[0]
  return { name: href?.split('/').pop(), media: attrs.get('media') }
}

export function embedStyles(html: string, css: string, filename?: string): string {
  if (/<\/style[\s/>]/i.test(css)) throw new Error('Invalid CSS')
  const parts = pageParts(html)
  if (filename) {
    const links = parts.filter((t) => t.tag === 'link' && !t.closing && styleLink(t.text)?.name === filename)
    const link = links[0]
    if (link && links.length === 1) {
      const media = styleLink(link.text)?.media
      const start = media ? '<style media="' + htmlAttribute(media) + '">' : '<style>'
      return html.slice(0, link.start) + start + css + '</style>' + html.slice(link.end)
    }
  }
  const head =
    parts.find((t) => t.tag === 'head' && t.closing)?.start ??
    parts.find((t) => t.tag === 'head' && !t.closing)?.end
  const offset =
    head ??
    parts.find((t) => t.tag === 'html' && !t.closing)?.end ??
    /^\s*<!doctype\s+html[^>]*>/i.exec(html)?.[0].length ??
    0
  const block = '<style>' + css + '</style>\n'
  return (
    html.slice(0, offset) + (head === undefined ? '<head>' + block + '</head>' : block) + html.slice(offset)
  )
}

export function appendPage(body: string, markup: string): string {
  const html = htmlSource(body)
  if (html === null) throw new Error('Expected HTML')
  const at =
    pageParts(html).find((t) => (t.tag === 'body' || t.tag === 'html') && t.closing)?.start ?? html.length
  return HTML_PREFIX + html.slice(0, at) + '\n' + markup + '\n' + html.slice(at)
}
