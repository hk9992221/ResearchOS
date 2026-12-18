import type { BibliographyFormat, Citation } from '@researchos/shared'

import { appError, AppErrorCode } from '../../../errors'
import { yearOf } from '../types'

export type { Citation }

export function extractDoi(text: string): string | undefined {
  const raw = text.match(/\b10\.\d{4,9}(?:\/|%2f)[^\s<>"'?#\\，。；、）】]+/iu)?.[0]
  if (!raw || raw.length > 2048) return
  let doi: string
  try {
    doi = decodeURIComponent(raw).toLowerCase().replace(/[.,;:!\]}]+$/u, '')
  } catch {
    return
  }
  // Keep parentheses in a DOI suffix, dropping any closing punctuation from prose.
  let extra = doi.split(')').length - doi.split('(').length
  while (extra-- > 0 && doi.endsWith(')')) doi = doi.slice(0, -1)
  if (/^10\.\d{4,9}\/[^\s\u0000-\u001f<>"?#\\]+$/u.test(doi) && !/\/\.{1,2}(\/|$)/u.test(doi)) return doi
}

function clean(value: string): string {
  return value.replace(/[\s\u0000-\u001f]+/gu, ' ').trim()
}

function webUrl(value?: string): string | undefined {
  if (!value || !/^https?:\/\//iu.test(value) || value.length > 8192) return
  try {
    const url = new URL(value)
    if (!url.username && !url.password) return url.href
  } catch {
    return
  }
}

export function normalizeCitation(entry: Citation): Citation {
  const url = webUrl(entry.url)
  return {
    ...entry, title: clean(entry.title), authors: entry.authors.map(clean).filter(Boolean),
    doi: extractDoi(entry.doi ?? '') ?? extractDoi(url ?? ''), url
  }
}

/** Omit absent fields so that an incomplete match can safely fill gaps in an existing row. */
export function toMetadata(entry: Citation): Record<string, unknown> {
  const data = normalizeCitation(entry)
  const creators = data.authors.map((author) => {
    const comma = author.indexOf(',')
    const name = comma < 0 ? { name: author, lastName: '', firstName: '' }
      : { lastName: author.slice(0, comma).trim(), firstName: author.slice(comma + 1).trim() }
    return { ...name, creatorType: 'author' }
  })
  const fields = {
    title: data.title, itemType: data.itemType, creators: creators.length ? creators : undefined,
    date: data.publishedDate ?? (data.year ? String(data.year) : undefined), DOI: data.doi, url: data.url,
    publicationTitle: data.venue, abstractNote: data.abstract, citationKey: data.citationKey,
    volume: data.volume, issue: data.issue, pages: data.pages, references: data.references
  }
  return Object.fromEntries(Object.entries(fields).filter(([, value]) => value !== undefined && value !== ''))
}

export function itemType(source: string): string {
  switch (source.toLowerCase().replace(/[\s_-]/gu, '')) {
    case 'article': case 'jour': case 'jfull': case 'journalarticle': return 'journalArticle'
    case 'inproceedings': case 'conference': case 'conf': case 'cpaper':
    case 'conferencepaper': case 'conferenceproceedings': case 'proceedingsarticle': return 'conferencePaper'
    case 'book': case 'editedbook': case 'ebook': case 'monograph': return 'book'
    case 'incollection': case 'inbook': case 'chap': case 'booksection': case 'bookchapter': return 'bookSection'
    case 'thes': case 'thesis': case 'dissertation': case 'mastersthesis': case 'phdthesis': return 'thesis'
    case 'rprt': case 'report': case 'techreport': return 'report'
    case 'postedcontent': case 'preprint': return 'preprint'
    default: return 'document'
  }
}

export function parseBibliography(text: string, format: BibliographyFormat): Citation[] {
  const input = text.replace(/^\uFEFF/u, '').replace(/\r\n?/gu, '\n')
  const entries = format === 'bibtex' ? bibtex(input) : format === 'ris' ? ris(input) : endnote(input)
  return entries.map(normalizeCitation).filter((entry) => entry.title)
}

const texSymbols: Record<string, string> = {
  textbackslash: '\\', textbraceleft: '{', textbraceright: '}', textasciitilde: '~', textasciicircum: '^'
}
const accents: Record<string, string> = {
  "'": '\u0301', '"': '\u0308', '\x60': '\u0300', '^': '\u0302', '~': '\u0303',
  '=': '\u0304', c: '\u0327', v: '\u030c', H: '\u030b', u: '\u0306', r: '\u030a'
}

function untex(value: string): string {
  const plain = value.replace(/\\(?:emph|textit|textbf|textsc|textrm)(?=\{)/gu, '')
    .replace(/\\(['"\x60^~=cvHur])(?:\{([a-zA-Z])\}|([a-zA-Z]))/gu,
      (raw, mark: string, grouped: string, letter: string) =>
        !grouped && /[a-zA-Z]/u.test(mark) ? raw : ((grouped ?? letter) + accents[mark]).normalize('NFC'))
  return clean(plain.replace(/\\(text(?:backslash|braceleft|braceright|asciitilde|asciicircum))\{\}|\\([{}&%$#_])|[{}]/gu,
    (_, name: string, literal: string) => texSymbols[name] ?? literal ?? ''))
}

function bibAuthors(raw: string): string[] {
  const authors: string[] = []
  let start = 0
  let depth = 0
  for (const match of raw.matchAll(/\\.|[{}]|\sand\s/giu)) {
    if (match[0] === '{') depth++
    else if (match[0] === '}') depth--
    else if (depth === 0 && !match[0].startsWith('\\')) {
      authors.push(untex(raw.slice(start, match.index)))
      start = match.index + match[0].length
    }
  }
  authors.push(untex(raw.slice(start)))
  return authors.filter(Boolean)
}

/** Walk the input once. A comma, quote or closing brace inside a protected group is text. */
function bibtex(text: string): Citation[] {
  const entries: Citation[] = []
  const strings = new Map<string, string>()
  const header = /%[^\n]*|@([a-z]+)\s*([{(])/giu
  let offset = 0
  let expanded = 0
  const skip = () => {
    while (offset < text.length) {
      if (/\s/u.test(text[offset]!)) offset++
      else if (text[offset] === '%') {
        const end = text.indexOf('\n', offset)
        offset = end < 0 ? text.length : end + 1
      } else break
    }
  }
  const group = (): string => {
    const open = text[offset++]
    const close = open === '{' ? '}' : open === '(' ? ')' : '"'
    const start = offset
    let braces = 0
    while (offset < text.length) {
      const char = text[offset++]
      if (char === '\\') offset++
      else if (braces === 0 && char === close) return text.slice(start, offset - 1)
      else if (char === '{') braces++
      else if (char === '}') braces--
    }
    throw appError(AppErrorCode.InvalidArgument, 'BibTeX 字段缺少结束符')
  }
  const value = () => {
    let result = ''
    for (;;) {
      skip()
      if (text[offset] === '{' || text[offset] === '"') result += group()
      else {
        const start = offset
        while (offset < text.length && !/[\s#%,})]/u.test(text[offset]!)) offset++
        const word = text.slice(start, offset)
        const macro = strings.get(word.toLowerCase())
        expanded += macro?.length ?? 0
        if (expanded > 16 * 1024 * 1024) throw appError(AppErrorCode.LimitExceeded, 'BibTeX 字符串展开过长')
        result += macro ?? word
      }
      skip()
      if (text[offset] !== '#') return result
      offset++
    }
  }
  for (let match = header.exec(text); match; match = header.exec(text)) {
    if (!match[1]) continue
    const type = match[1].toLowerCase()
    offset = header.lastIndex
    const close = match[2] === '(' ? ')' : '}'
    if (type === 'comment' || type === 'preamble') {
      offset--
      group()
      header.lastIndex = offset
      continue
    }
    const fields = new Map<string, string>()
    let citationKey: string | undefined
    if (type !== 'string') {
      const start = offset
      while (offset < text.length && text[offset] !== ',' && text[offset] !== close) offset++
      citationKey = clean(text.slice(start, offset)) || undefined
    }
    skip()
    while (offset < text.length && text[offset] !== close) {
      if (text[offset] === ',') {
        offset++
        skip()
        continue
      }
      const start = offset
      while (offset < text.length && /[\w.:/-]/u.test(text[offset]!)) offset++
      const field = text.slice(start, offset).toLowerCase()
      skip()
      if (!field || text[offset++] !== '=') throw appError(AppErrorCode.InvalidArgument, 'BibTeX 字段格式错误')
      const raw = value()
      if (type === 'string') strings.set(field, raw)
      else fields.set(field, raw)
    }
    if (text[offset] !== close) throw appError(AppErrorCode.InvalidArgument, 'BibTeX 条目缺少结束符')
    header.lastIndex = offset + 1
    if (type === 'string') continue
    const get = (name: string) => untex(fields.get(name) ?? '') || undefined
    entries.push({
      title: get('title') ?? '', authors: bibAuthors(fields.get('author') ?? ''), citationKey,
      itemType: itemType(type), year: yearOf(get('year') ?? get('date') ?? '') || undefined,
      venue: get('journal') ?? get('journaltitle') ?? get('booktitle'), doi: get('doi'), url: get('url'),
      abstract: get('abstract'), volume: get('volume'), issue: get('number') ?? get('issue'), pages: get('pages')
    })
  }
  return entries
}

function ris(text: string): Citation[] {
  const entries: Citation[] = []
  const fields = new Map<string, string>()
  let authors: string[] = []
  let tag = ''
  let content = ''
  const flush = () => {
    const value = clean(content)
    if (!value) return
    if (tag === 'AU' || tag === 'A1') authors.push(value)
    else if (!fields.has(tag)) fields.set(tag, value)
  }
  const finish = () => {
    const get = (name: string) => fields.get(name)
    const start = get('SP')
    const end = get('EP')
    const title = get('TI') ?? get('T1') ?? get('CT')
    if (fields.size) entries.push({
      title: title ?? get('BT') ?? '', authors, itemType: itemType(get('TY') ?? ''),
      venue: get('JF') ?? get('JO') ?? get('T2') ?? get('JA') ?? get('J2') ?? (title && get('BT')),
      year: yearOf(get('PY') ?? get('Y1') ?? get('DA') ?? '') || undefined,
      doi: get('DO') ?? get('M3'), url: get('UR'), citationKey: get('LB') ?? get('ID'),
      abstract: get('AB') ?? get('N2'), volume: get('VL'), issue: get('IS'),
      pages: start && end && start !== end ? start + '-' + end : start
    })
    fields.clear()
    authors = []
  }
  for (const line of text.split('\n')) {
    const match = /^\s*([A-Z][A-Z0-9])\s+-\s*(.*)$/iu.exec(line)
    if (!match) {
      if (tag) content += ' ' + line
      continue
    }
    flush()
    tag = match[1]!.toUpperCase()
    content = match[2]!
    if (tag === 'TY' || tag === 'ER') finish()
  }
  flush()
  finish()
  return entries
}

const entities: Record<string, string> = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: ' ' }

export function decodeEntities(value: string): string {
  return value.replace(/&(#x[\da-f]{1,6}|#\d{1,7}|amp|lt|gt|quot|apos|nbsp);/giu, (raw, entity: string) => {
    if (!entity.startsWith('#')) return entities[entity.toLowerCase()]!
    const code = Number(entity.slice(1).replace(/^x/iu, '0x'))
    return code > 0 && code <= 0x10ffff && (code < 0xd800 || code > 0xdfff) ? String.fromCodePoint(code) : raw
  })
}

const endnoteTags = new Set([
  'ref-type', 'title', 'author', 'year', 'secondary-title', 'full-title', 'electronic-resource-num',
  'doi', 'url', 'label', 'volume', 'number', 'pages', 'abstract'
])

/** Read only record fields, including their inline style spans. Never resolve DTDs or custom entities. */
function endnote(text: string): Citation[] {
  const entries: Citation[] = []
  const stack: string[] = []
  const fields = new Map<string, string>()
  const get = (tag: string) => fields.get(tag)
  const malformed = () => appError(AppErrorCode.InvalidArgument, 'EndNote XML 格式错误或包含不支持的声明')
  let authors: string[] = []
  let inRecord = false
  let field = ''
  let content = ''
  const tokens = /[^<]+|<!--[\s\S]*?-->|<\?[\s\S]*?\?>|<!\[CDATA\[[\s\S]*?\]\]>|<(\/?)([\w:.-]+)(?=[\s/>])((?:"[^"]*"|'[^']*'|[^<>"'])*)>/yu
  while (tokens.lastIndex < text.length) {
    const match = tokens.exec(text)
    if (!match) throw malformed()
    const raw = match[0]
    if (!match[2]) {
      if (field && raw.startsWith('<![CDATA[')) content += raw.slice(9, -3)
      else if (field && !raw.startsWith('<')) content += decodeEntities(raw)
      continue
    }
    const tag = match[2].toLowerCase().split(':').pop()!
    if (!match[1]) {
      if (raw.endsWith('/>')) continue
      if (stack.length >= 64) throw malformed()
      const parent = stack.at(-1)
      stack.push(tag)
      if (tag === 'record') {
        if (inRecord) throw malformed()
        inRecord = true
      } else if (inRecord && !field && endnoteTags.has(tag)) {
        if (tag === 'author' && parent !== 'authors') continue
        field = tag
        content = ''
        const type = tag === 'ref-type' && /\bname\s*=\s*["']([^"']+)["']/iu.exec(match[3]!)?.[1]
        if (type) fields.set(tag, type)
      }
    } else {
      if (stack.pop() !== tag) throw malformed()
      if (tag === field) {
        const value = clean(content)
        if (tag === 'author') authors.push(value)
        else if (value && !fields.has(tag)) fields.set(tag, value)
        field = ''
      } else if (tag === 'record') {
        entries.push({
          title: get('title') ?? '', authors, itemType: itemType(get('ref-type') ?? ''),
          venue: get('secondary-title') ?? get('full-title'), year: yearOf(get('year') ?? '') || undefined,
          doi: get('electronic-resource-num') ?? get('doi'), url: get('url'), citationKey: get('label'),
          volume: get('volume'), issue: get('number'), pages: get('pages'), abstract: get('abstract')
        })
        inRecord = false
        fields.clear()
        authors = []
      }
    }
  }
  if (stack.length) throw malformed()
  return entries
}
