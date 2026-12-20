import { createHash } from 'node:crypto'
import { readFile } from 'node:fs/promises'
import type { BibliographyFormat, Citation, DiscoveryKind } from '@researchos/shared'
import { appError, AppErrorCode } from '../../../errors'
import { newId } from '../../../ids'
import type { PdfParser } from '../../search/types'
import type { LiteratureContext } from '../context'
import { paperMetadataOf } from '../types'
import { extractDoi, normalizeCitation, parseBibliography, toMetadata } from './bibliography'
import { findPaperByZotero, matchingPapers, projectRow } from './query'
import { searchWorks } from './providers'
import { requireFolder } from './folders'
import { discardNewCopy, linkImported } from './import'
import { PaperOrganization, requireLinked } from './organization'

function identity(entry: Citation) {
  const data = entry.doi || [entry.title, entry.year, entry.authors, entry.venue]
  return 'ref_' + createHash('sha256').update(JSON.stringify(data).normalize('NFKC').toLowerCase()).digest('hex')
}

function validEntry(entry: Citation) {
  if (entry.doi?.trim() && !extractDoi(entry.doi)) throw appError(AppErrorCode.InvalidArgument, 'DOI 格式无效')
  const value = normalizeCitation(entry)
  if (!value.title) throw appError(AppErrorCode.InvalidArgument, '请填写文献标题')
  return value
}

export class LibraryCatalog extends PaperOrganization {
  protected readonly abort = new AbortController()
  constructor(ctx: LiteratureContext, private readonly parser?: PdfParser) {
    super(ctx)
  }

  parseBib(text: string, format: BibliographyFormat) {
    if (Buffer.byteLength(text) > 8 * 1024 * 1024) throw appError(AppErrorCode.InvalidArgument, '文件超过 8 MiB')
    return parseBibliography(text, format)
  }

  importEntries(projectId: string, entries: Citation[], folderId?: string, actor: 'mcp' | 'user' = 'user') {
    this.ctx.requireActive(projectId)
    const { db } = this.ctx.project(projectId)
    if (folderId) requireFolder(db, folderId)
    const input = entries.map(validEntry)
    const known = new Map<string, string>()
    for (const { row } of matchingPapers(this.ctx, { projectId })) {
      const doi = extractDoi(paperMetadataOf(row).doi)
      if (doi) known.set(doi, row.id)
    }
    let imported = 0
    const insert = this.ctx.global().db.prepare(`INSERT INTO papers(id,zotero_library_id,zotero_key,
      metadata,file_state,imported_at,updated_at) VALUES (?, 'local', ?, ?, 'missing', ?, ?)`)
    const linked = db.prepare('SELECT 1 FROM project_papers WHERE paper_id = ?')
    for (const entry of input) {
      const key = identity(entry)
      const existing = (entry.doi && known.get(entry.doi)) || findPaperByZotero(this.ctx, 'local', key)?.id
      const paperId = existing || newId(this.ctx.clock)
      if (!existing) {
        const now = this.ctx.now()
        insert.run(paperId, key, JSON.stringify(toMetadata(entry)), now, now)
      }
      try {
        if (!linked.get(paperId)) imported++
        linkImported(this.ctx, projectId, { libraryId: 'local', key, title: entry.title },
          paperId, null, actor, folderId ? [folderId] : [], !existing)
      } catch (error) {
        if (!existing) discardNewCopy(this.ctx, projectId, paperId)
        throw error
      }
      if (entry.doi) known.set(entry.doi, paperId)
    }
    return { imported, reused: input.length - imported }
  }

  updateEntry(projectId: string, paperId: string, entry: Citation) {
    const updated = this.write(projectId, db => {
      requireLinked(db, projectId, paperId)
      const record = projectRow(this.ctx, projectId, paperId)
      const before = JSON.parse(record.metadata) as Record<string, unknown>
      const data = toMetadata(validEntry(entry))
      // The editor exposes only authors and a publication year. Preserve other
      // roles, names with extra Zotero fields and the original date precision.
      const original = paperMetadataOf(record)
      if (entry.year && entry.year === original.year) data.date = original.date
      const otherCredits = original.creators.filter(c => c.creatorType && c.creatorType !== 'author')
      const names = original.creators.filter(c => !c.creatorType || c.creatorType === 'author')
        .map(c => c.name || [c.lastName, c.firstName].filter(Boolean).join(', '))
      if (original.creators.length && JSON.stringify(names) === JSON.stringify(entry.authors)) {
        data.creators = original.creators
      } else if (otherCredits.length) {
        data.creators = [...(Array.isArray(data.creators) ? data.creators : []), ...otherCredits]
      }
      if (before.proceedingsTitle && entry.venue !== undefined) before.proceedingsTitle = entry.venue
      for (const k of ['authors', 'creators', 'year', 'date', 'doi', 'DOI', 'url', 'publicationTitle',
        'abstractNote', 'citationKey', 'citekey', 'volume', 'issue', 'pages', 'references']) delete before[k]
      const metadata = JSON.stringify({ ...before, ...data })
      db.prepare(`INSERT INTO paper_library(project_id,paper_id,metadata) VALUES (?,?,?)
        ON CONFLICT(project_id,paper_id) DO UPDATE SET metadata=excluded.metadata`).run(projectId, paperId, metadata)
      return true
    })
    this.ctx.notifyIndex(paperId, 'paper.updated', '修正文献信息')
    return { updated }
  }

  async metadata(projectId: string, paperId: string) {
    requireLinked(this.ctx.project(projectId).db, projectId, paperId)
    const row = projectRow(this.ctx, projectId, paperId)
    const meta = paperMetadataOf(row)
    let doi = extractDoi(meta.doi) ?? extractDoi(meta.url) ?? extractDoi(meta.title)
    let title = meta.title.trim()
    if (!doi && this.parser && row.filePath) {
      try {
        const file = this.ctx.files.stat(paperId, row.filePath)
        if (file.size <= 64 * 1024 * 1024) {
          const data = await readFile(file.absolutePath, { signal: this.abort.signal })
          const { blocks } = await this.parser.parse(data, { maxPage: 1 })
          doi = extractDoi(blocks.map(block => block.text).join('\n'))
          // A single short heading is a better fallback than a local download filename.
          const heading = blocks.map(b => b.text.trim()).find(s => s.length >= 12 &&
            s.length <= 240 && !s.includes('@') && !/^(abstract|https?:|arxiv|copyright|www\.)/iu.test(s))
          if (heading && row.zoteroLibraryId === 'local' && !meta.authors) title = heading
        }
      } catch {
        this.abort.signal.throwIfAborted()
        // Unreadable PDFs can still be looked up by their saved title.
      }
    }
    if (!doi && !title) return []
    return searchWorks(doi ? { kind: 'doi', value: doi } : { kind: 'title', value: title.slice(0, 240), limit: 5 },
      this.abort.signal)
  }

  discover(kind: DiscoveryKind, value: string) {
    return searchWorks({ kind, value, limit: 50 }, this.abort.signal)
  }
}
