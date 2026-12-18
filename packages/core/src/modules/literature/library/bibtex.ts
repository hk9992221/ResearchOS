import type { BibTeXExport, BibTeXRequest } from '@researchos/shared'
import { AppErrorCode, appError } from '../../../errors'
import type { LiteratureContext } from '../context'
import { yearOf, type PaperRow } from '../types'
import { projectRow, matchingPapers } from './query'

type Entry = Pick<PaperRow, 'id' | 'metadata' | 'zoteroKey' | 'zoteroLibraryId'>
type Fields = Record<string, unknown>

function text(value: unknown): string {
  if (typeof value === 'number' && Number.isFinite(value)) return String(value)
  return typeof value === 'string' ? value.replace(/[\s\u0000-\u001f]+/gu, ' ').trim() : ''
}

function metadata(raw: string): Fields {
  try {
    const value: unknown = JSON.parse(raw)
    if (value && typeof value === 'object' && !Array.isArray(value)) return value as Fields
  } catch {
    // Keep even an incomplete record in a selected export.
  }
  return {}
}

// Metadata contains plain text. Do not let TeX commands or unpaired braces escape the field.
const escapes: Record<string, string> = {
  '\\': '\\textbackslash{}', '{': '\\textbraceleft{}', '}': '\\textbraceright{}',
  '~': '\\textasciitilde{}', '^': '\\textasciicircum{}'
}
function tex(value: string): string {
  return value.replace(/[\\{}~^&%$#_]/gu, (char) => escapes[char] ?? '\\' + char)
}

function names(data: Fields, role: 'author' | 'editor'): string {
  const result: string[] = []
  for (const entry of Array.isArray(data.creators) ? data.creators : []) {
    if (!entry || typeof entry !== 'object') continue
    const creator = entry as Fields
    if ((text(creator.creatorType) || 'author') !== role) continue
    const literal = text(creator.name)
    const first = text(creator.firstName)
    const last = text(creator.lastName)
    if (literal) result.push('{' + tex(literal) + '}')
    else if (last || first) result.push([last, first].filter(Boolean).map(tex).join(', '))
  }
  if (!result.length && role === 'author' && text(data.authors)) return tex(text(data.authors))
  return result.join(' and ')
}

function entryType(data: Fields): string {
  switch (text(data.itemType)) {
    case 'journalArticle': case 'magazineArticle': case 'newspaperArticle': return 'article'
    case 'conferencePaper': return 'inproceedings'
    case 'book': return 'book'
    case 'bookSection': return 'incollection'
    case 'report': return 'techreport'
    case 'thesis':
      if (/master|硕士/iu.test(text(data.thesisType))) return 'mastersthesis'
      if (/ph\.?\s?d|doctor|博士/iu.test(text(data.thesisType))) return 'phdthesis'
      return 'misc'
    default: return 'misc'
  }
}

function keyFor(row: Entry, data: Fields, used: Set<string>): string {
  const extra = typeof data.extra === 'string' ? data.extra : ''
  const custom = text(data.citationKey) || text(data.citekey) ||
    extra.match(/^[ \t]*citation key:[ \t]*(\S+)[ \t]*$/im)?.[1] || ''
  const source = row.zoteroLibraryId === 'local' ? row.zoteroKey.slice(0, 12) : row.zoteroKey
  const fallback = source.replace(/[^a-zA-Z0-9._-]/gu, '') || row.id
  const base = /^[a-zA-Z0-9][a-zA-Z0-9._:+/-]*$/u.test(custom) ? custom : 'ros_' + fallback
  let key = base
  let suffix = 2
  while (used.has(key.toLowerCase())) key = base + '_' + suffix++
  used.add(key.toLowerCase())
  return key
}

export function formatBibTeX(rows: Iterable<Entry>): BibTeXExport {
  const used = new Set<string>()
  const entries: string[] = []
  let incomplete = 0
  const citeKeys: Record<string, string> = Object.create(null)
  const incompleteIds: string[] = []
  for (const row of rows) {
    const data = metadata(row.metadata)
    const type = entryType(data)
    const citeKey = keyFor(row, data, used)
    citeKeys[row.id] = citeKey
    const title = text(data.title)
    const author = names(data, 'author')
    const editor = names(data, 'editor')
    const year = yearOf(text(data.date)) || yearOf(text(data.year))
    const fields: string[] = []
    const put = (name: string, value: string) => {
      if (value) fields.push('  ' + name + ' = {' + value + '}')
    }
    const field = (name: string, value: unknown) => put(name, tex(text(value)))
    if (title) put('title', '{' + tex(title) + '}')
    put('author', author)
    put('editor', editor)
    if (!author && !editor) field('key', citeKey)
    if (year) field('year', year)
    if (type === 'article') field('journal', data.publicationTitle)
    if (type === 'inproceedings') field('booktitle', data.proceedingsTitle || data.conferenceName || data.publicationTitle)
    if (type === 'incollection') field('booktitle', data.bookTitle || data.publicationTitle)
    if (type === 'techreport') field('institution', data.institution)
    if (type === 'phdthesis' || type === 'mastersthesis') field('school', data.university)
    field('volume', data.volume)
    if (type === 'article') field('number', data.issue || data.number)
    else if (type === 'techreport') field('number', data.reportNumber || data.number)
    else if (!text(data.volume)) field('number', data.number)
    field('pages', text(data.pages).replace(/(\d)\s*[-–—]\s*(?=\d)/gu, '$1--'))
    field('series', data.series)
    field('edition', data.edition)
    field('publisher', data.publisher)
    field('address', data.place)
    field('isbn', data.ISBN || data.isbn)
    field('issn', data.ISSN || data.issn)
    const doi = (text(data.DOI) || text(data.doi)).replace(/^(?:https?:\/\/(?:dx\.)?doi\.org\/|doi:\s*)/iu, '')
    const url = text(data.url)
    // URL and DOI fields are verbatim. Preserve query separators and encode structural characters.
    const verbatim = (value: string) => value.replace(/[{}\\\s]/gu, encodeURIComponent)
    if (/^10\.\d+\//u.test(doi)) put('doi', verbatim(doi))
    if (/^https?:\/\//iu.test(url)) put('url', verbatim(url))
    if (!title || !(author || editor) || !year) { incomplete++; incompleteIds.push(row.id) }
    entries.push('@' + type + '{' + citeKey + ',\n' + fields.join(',\n') + '\n}\n')
  }
  return { count: entries.length, incomplete, content: entries.join('\n'), citeKeys, incompleteIds }
}

function* exportRows(ctx: LiteratureContext, request: BibTeXRequest) {
  const { projectId } = request
  if ('paperIds' in request) {
    const linked = ctx.project(projectId).db.prepare('SELECT 1 FROM project_papers WHERE project_id = ? AND paper_id = ?')
    for (const id of new Set(request.paperIds)) {
      if (!linked.get(projectId, id)) throw appError(AppErrorCode.NotFound, '所选文献已不在当前项目中，请刷新后重试')
      yield projectRow(ctx, projectId, id)
    }
  } else {
    for (const { row } of matchingPapers(ctx, { ...request.filters, projectId })) yield row
  }
}

export function exportBibTeX(ctx: LiteratureContext, request: BibTeXRequest): BibTeXExport {
  return formatBibTeX(exportRows(ctx, request))
}
