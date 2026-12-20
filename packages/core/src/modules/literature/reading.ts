import { z } from 'zod'
import type { PaperScope, ReadingLocation, ReadingView, ReadingAnchor } from '@researchos/shared'
import { appError, AppErrorCode } from '../../errors'
import { newId } from '../../ids'
import type { LiteratureContext } from './context'
import { requireLinked } from './library/organization'
import type { PaperAttachments } from './library/attachments'

const key = z.string().min(1).max(128)
const coordinate = z.number().min(0).max(1)
const documentSchema = z.object({
  version: z.literal(1), sourceRevision: key, parser: z.string().max(256),
  blocks: z.array(z.object({
    id: key, kind: z.enum(['heading','text','figure','table','formula','reference']),
    level: z.number().int().min(1).max(6).optional(), text: z.string().max(1_000_000),
    image: z.string().max(16_000_000).regex(/^data:image\/(?:jpeg|png|webp);base64,[A-Za-z0-9+/=]+$/u).optional(),
    regions: z.array(z.object({ pageNo: z.number().int().positive(),
      rotation: z.number().int().min(0).max(359).optional(),
      rect: z.object({ x: coordinate, y: coordinate, width: coordinate, height: coordinate }).optional()
    })).max(1000)
  })).min(1).max(100_000)
})
const translationSchema = z.object({
  version: z.literal(1), documentId: key, language: z.literal('zh-CN'),
  model: z.string(), glossary: z.string().optional(),
  entries: z.array(z.object({ blockId: key, sourceHash: key, text: z.string().max(1_000_000),
    status: z.enum(['done','failed']) })).max(100_000)
})
function bad(): never { throw appError(AppErrorCode.InvalidArgument, 'Invalid reading version or location') }

export class PaperReading {
  constructor(private readonly ctx: LiteratureContext, private readonly files: PaperAttachments) {}

  load(projectId: string, paperId: string, documentId: string, translationId?: string): ReadingView {
    const item = this.files.get(projectId, paperId, documentId)
    const document = documentSchema.parse(this.files.read(projectId, paperId, documentId))
    if (item.kind !== 'document' || item.parentRevision !== document.sourceRevision ||
        this.files.get(projectId, paperId, document.sourceRevision).kind !== 'pdf') bad()
    const ids = new Set(document.blocks.map(block => block.id))
    if (ids.size !== document.blocks.length) bad()
    if (!translationId) return { document }
    const version = this.files.get(projectId, paperId, translationId)
    if (version.kind !== 'translation' || version.parentRevision !== documentId) bad()
    const translation = translationSchema.parse(this.files.read(projectId, paperId, translationId))
    if (translation.documentId !== documentId || translation.entries.some(entry => !ids.has(entry.blockId)) ||
        new Set(translation.entries.map(entry => entry.blockId)).size !== translation.entries.length) bad()
    return { document, translation }
  }

  private db(projectId: string, paperId: string) {
    const db = this.ctx.project(projectId).db
    requireLinked(db, projectId, paperId)
    return db
  }

  anchors(projectId: string, paperId: string): ReadingAnchor[] {
    const rows = this.db(projectId, paperId).prepare(
      'SELECT id, locator, quote, created_at createdAt FROM paper_anchors WHERE paper_id=? ORDER BY created_at DESC'
    ).all(paperId) as { id: string; locator: string; quote: string; createdAt: string }[]
    return rows.map(row => ({ ...row, locator: JSON.parse(row.locator) as ReadingLocation }))
  }

  mark({ projectId, paperId, locator, quote }: PaperScope & { locator: ReadingLocation; quote: string }): ReadingAnchor {
    this.ctx.requireActive(projectId)
    const { documentId, translationId, blockId, endBlockId, language, charStart, charEnd } = locator
    const { document, translation } = this.load(projectId, paperId, documentId, translationId)
    const first = document.blocks.findIndex(b => b.id === blockId)
    const last = endBlockId ? document.blocks.findIndex(b => b.id === endBlockId) : first
    if (first < 0 || last < first || !quote.trim() || quote.length > 20_000 || charStart < 0 || charEnd < 0) bad()
    const translated = new Map(translation?.entries.filter(e => e.status === 'done').map(e => [e.blockId, e.text]))
    if ((language === 'source') !== !translationId || !Number.isSafeInteger(charStart) || !Number.isSafeInteger(charEnd)) bad()
    const parts = document.blocks.slice(first,last+1).map(b=>language === 'source' ?
      (b.kind === 'formula' || b.kind === 'table' ? '' : b.text) : translated.get(b.id) ?? '')
    if (!parts[0] || !parts[parts.length-1]) bad()
    const texts = parts.filter(Boolean)
    if (charStart > texts[0]!.length || charEnd > texts[texts.length - 1]!.length) bad()
    const selected = texts.map((text, index) => text.slice(index === 0 ? charStart : 0,
      index === texts.length - 1 ? charEnd : undefined)).join('\n')
    if (selected !== quote) bad()
    const pageNo = document.blocks[first]!.regions[0]?.pageNo
    const position = { ...locator, ...(pageNo ? { pageNo } : {}) }
    const db = this.db(projectId, paperId)
    const json = JSON.stringify(position)
    const found = db.prepare('SELECT id,created_at createdAt FROM paper_anchors WHERE paper_id=? AND locator=? AND quote=?')
      .get(paperId, json, quote) as { id: string; createdAt: string } | undefined
    if (found) return { ...found, locator: position, quote }
    const id = newId()
    const createdAt = this.ctx.now()
    db.prepare('INSERT INTO paper_anchors(id,paper_id,revision_id,locator,quote,created_at) VALUES(?,?,?,?,?,?)')
      .run(id, paperId, translationId ?? documentId, json, quote, createdAt)
    return { id, locator: position, quote, createdAt }
  }
}
