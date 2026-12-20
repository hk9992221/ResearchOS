import { createHash } from 'node:crypto'
import { EMPTY_PAPER_NOTE_FIELDS, type LiteratureCommands, type LiteratureMatrix, type MatrixCell, type MatrixColumn, type MatrixEntry, type ReviewComparisonPage } from '@researchos/shared'
import { decodeFields } from './library/papernote'

import type { Db } from '../../db/open'
import { appError, AppErrorCode } from '../../errors'
import { newId } from '../../ids'
import type { AiGateway } from '../ai/gateway'
import type { PdfParser } from '../search/types'
import type { LiteratureContext } from './context'
import { matchingPapers, projectRow } from './library/query'
import { requireLinked } from './library/organization'
import { paperMetadataOf } from './types'
import { comparisonPaper, extractFields, matrixSources, suggestFields } from './matrix-extraction'

export type MatrixAi = Pick<AiGateway, 'chatStructured'>
type ExtractCommand = LiteratureCommands['literature.matrix.extract']

function layout(db: Db) {
  const columns = db.prepare(
    'SELECT id, name, instruction FROM literature_matrix_columns ORDER BY position, id'
  ).all() as MatrixColumn[]
  const base = createHash('sha256').update(JSON.stringify(columns)).digest('hex')
  return { columns, base }
}

function checkLayout(db: Db, base: string) {
  const current = layout(db)
  if (current.base !== base) throw appError(AppErrorCode.Conflict, '对比列已变更，请重新打开矩阵')
  return current.columns
}

function cellReader(db: Db, projectId: string) {
  const read = db.prepare('SELECT content FROM literature_matrix_cells WHERE project_id = ? AND paper_id = ?').pluck()
  return (paperId: string) => (read.all(projectId, paperId) as string[]).map(json => JSON.parse(json) as MatrixCell)
}

function store(db: Db, projectId: string, paperId: string, cell: MatrixCell) {
  db.prepare(`INSERT INTO literature_matrix_cells(project_id, paper_id, column_id, content)
    VALUES (?, ?, ?, ?) ON CONFLICT(project_id, paper_id, column_id) DO UPDATE SET content=excluded.content`)
    .run(projectId, paperId, cell.columnId, JSON.stringify(cell))
  return cell
}

function clean(entry: MatrixEntry): MatrixEntry {
  const value = entry.value.trim()
  const hasPage = entry.source === 'pdf' || (entry.source === 'annotation' && !entry.anchorId)
  if (entry.missing && value || !entry.missing && !value && entry.confirmed) {
    throw appError(AppErrorCode.InvalidArgument, '请填写对比结果或标记为未提及')
  }
  if (hasPage && (entry.page === null || !Number.isSafeInteger(entry.page) || entry.page < 1)) {
    throw appError(AppErrorCode.InvalidArgument, '请填写有效的原文页码')
  }
  return { ...entry, annotationId: entry.source === 'annotation' ? entry.annotationId : undefined,
    value, page: hasPage ? entry.page : null, quote: entry.quote.trim(), locator: entry.locator.trim() }
}

/** Column identity survives edits. Paper IDs always come from the current project's library. */
export class LiteratureMatrixService {
  private readonly abort = new AbortController()

  constructor(
    private readonly ctx: LiteratureContext,
    private readonly parser?: PdfParser,
    private readonly ai?: MatrixAi
  ) {}

  close() {
    this.abort.abort()
  }

  get({ projectId, paperIds, filters }: LiteratureCommands['literature.matrix.get']['req']): LiteratureMatrix {
    const { db } = this.ctx.project(projectId)
    const selected = paperIds ? new Set(paperIds) : null
    const read = cellReader(db, projectId)
    const rows: LiteratureMatrix['rows'] = []
    for (const { row, broken } of matchingPapers(this.ctx, { ...filters, projectId })) {
      if (selected && !selected.has(row.id)) continue
      const meta = paperMetadataOf(row)
      rows.push({
        paperId: row.id, title: meta.title, authors: meta.authors, year: meta.year || null,
        hasPdf: !!row.filePath && row.fileState === 'ok' && !(broken ?? this.ctx.files.missing(row.id, row.filePath)),
        ...(row.revisionId ? { revisionId:row.revisionId } : {}),
        cells: read(row.id)
      })
    }
    if (selected) {
      const order = new Map([...selected].map((id, index) => [id, index]))
      rows.sort((left, right) => order.get(left.paperId)! - order.get(right.paperId)!)
    }
    return { ...layout(db), rows }
  }

  comparison({ projectId, paperIds, filters, offset, limit }: LiteratureCommands['literature.overview.comparison']['req']): ReviewComparisonPage {
    this.ctx.requireProject(projectId)
    const { db } = this.ctx.project(projectId)
    const selected = paperIds === undefined ? null : [...new Set(paperIds)]
    const wanted = selected && new Set(selected)
    const matched = [...matchingPapers(this.ctx, { ...(selected ? {} : filters), projectId }, true)]
      .filter(({ row }) => !wanted || wanted.has(row.id))
    const byId = new Map(matched.map(item => [item.row.id, item]))
    const ordered = selected ? selected.flatMap(id => byId.has(id) ? [byId.get(id)!] : []) : matched
    const visible = ordered.slice(offset, offset + limit)
    const ids = visible.map(({ row }) => row.id)
    const noteIds = visible.flatMap(({ noteId }) => noteId ? [noteId] : [])
    const notes = new Map<string, { id: string; meta_json: string; file_state: string }>()
    if (noteIds.length) {
      for (const note of db.prepare('SELECT id, meta_json, file_state FROM notes WHERE id IN (' +
        noteIds.map(() => '?').join(',') + ')').all(...noteIds) as Array<{ id: string; meta_json: string; file_state: string }>) {
        notes.set(note.id, note)
      }
    }
    const cells = new Map<string, MatrixCell[]>()
    if (ids.length) {
      const values = db.prepare('SELECT paper_id, content FROM literature_matrix_cells WHERE project_id = ? AND paper_id IN (' +
        ids.map(() => '?').join(',') + ')').all(projectId, ...ids) as Array<{ paper_id: string; content: string }>
      for (const { paper_id, content } of values) {
        const entries = cells.get(paper_id) ?? []
        entries.push(JSON.parse(content) as MatrixCell)
        cells.set(paper_id, entries)
      }
    }
    const rows: ReviewComparisonPage['rows'] = visible.map(({ row, noteId }) => {
      const meta = paperMetadataOf(row)
      const note = noteId ? notes.get(noteId) : undefined
      return {
        paperId: row.id, title: meta.title, year: meta.year || null, authors: meta.authors,
        venue: meta.publicationTitle, sourceState: row.sourceState, noteId,
        fields: note ? decodeFields(note.meta_json) : { ...EMPTY_PAPER_NOTE_FIELDS },
        noteStatus: noteId ? (note && note.file_state !== 'missing' ? 'ready' : 'error') : 'missing',
        cells: cells.get(row.id) ?? []
      }
    })
    return { rows, columns: layout(db).columns, total: ordered.length, offset, limit,
      missingIds: selected?.filter(id => !byId.has(id)) ?? [] }
  }

  configure({ projectId, base, columns }: LiteratureCommands['literature.matrix.configure']['req']) {
    this.ctx.requireActive(projectId)
    const handle = this.ctx.project(projectId)
    const { db } = handle
    return this.ctx.inTx(handle, () => {
      const removed = new Set(checkLayout(db, base).map(c => c.id))
      const names = new Set<string>()
      const write = db.prepare(`INSERT INTO literature_matrix_columns(id, name, instruction, position)
        VALUES (?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET
        name=excluded.name, instruction=excluded.instruction, position=excluded.position`)
      columns.forEach(({ id, name, instruction }, position) => {
        const key = name.trim().normalize('NFC').toLowerCase()
        if (!key || names.has(key)) throw appError(AppErrorCode.InvalidArgument, '请为每一列填写不同的名称')
        if (id && !removed.delete(id)) throw appError(AppErrorCode.InvalidArgument, '对比列无效或重复')
        names.add(key)
        write.run(id ?? newId(this.ctx.clock), name.trim(), instruction.trim(), position)
      })
      const remove = db.prepare('DELETE FROM literature_matrix_columns WHERE id = ?')
      for (const id of removed) remove.run(id)
      return layout(db)
    })
  }

  save({ projectId, paperId, columnId, entry, base }: LiteratureCommands['literature.matrix.save']['req'], actor: 'user' | 'mcp' = 'user') {
    this.ctx.requireActive(projectId)
    const handle = this.ctx.project(projectId)
    const { db } = handle
    return this.ctx.inTx(handle, () => {
      requireLinked(db, projectId, paperId)
      const name = db.prepare('SELECT name FROM literature_matrix_columns WHERE id = ?').pluck().get(columnId)
      if (typeof name !== 'string') throw appError(AppErrorCode.NotFound, '对比列已删除')
      const prior = cellReader(db, projectId)(paperId).find(c => c.columnId === columnId)
      if ((prior?.revision ?? null) !== base) {
        throw appError(AppErrorCode.Conflict, '单元格已更新，请重新打开后核对')
      }
      const paper = projectRow(this.ctx, projectId, paperId)
      const title = paperMetadataOf(paper).title
      const log = (action: string) => this.ctx.events.emit(handle, {
        type: 'entity.updated', entityType: 'paper', entityId: paperId, actor,
        new: { matrix_column: columnId, confirmed: entry?.confirmed ?? null },
        summary: action + '对比项「' + name + '」' + (title ? ' · ' + title : '')
      })
      if (!entry) {
        if (!prior) return null
        db.prepare('DELETE FROM literature_matrix_cells WHERE project_id = ? AND paper_id = ? AND column_id = ?')
          .run(projectId, paperId, columnId)
        log('清空')
        return null
      }
      const next = clean(entry)
      delete next.revisionId
      if (next.anchorId) {
        if (next.source !== 'annotation' || next.annotationId ||
          !db.prepare('SELECT 1 FROM paper_anchors WHERE paper_id=? AND id=?').get(paperId,next.anchorId))
          throw appError(AppErrorCode.InvalidArgument, 'Invalid reading anchor')
      } else if (next.annotationId && next.annotationId === prior?.annotationId && next.page === prior?.page) {
        next.revisionId = prior.revisionId
      } else if (next.annotationId) {
        const mark = db.prepare("SELECT page_no,json_extract(locator,'$.revisionId') rid FROM paper_annotations WHERE id = ? AND project_id = ? AND paper_id = ?")
          .get(next.annotationId, projectId, paperId) as { page_no: number; rid?: string } | undefined
        next.revisionId = mark?.rid ?? paper.originalRevision ?? undefined
        if (!mark || mark.page_no !== next.page) throw appError(AppErrorCode.InvalidArgument, '原文高亮不属于该文献或页码不符')
      }
      if (next.page && !next.annotationId) {
        next.revisionId = prior && prior.page === next.page && prior.source === next.source ? prior.revisionId : paper.revisionId
      }
      const confirmedDraft = prior?.origin === 'ai' && next.confirmed &&
        (['value', 'missing', 'source', 'page', 'quote', 'locator', 'annotationId', 'anchorId','revisionId'] as const).every(key => next[key] === prior[key])
      const saved = store(db, projectId, paperId, {
        ...next, columnId, revision: newId(this.ctx.clock), origin: confirmedDraft ? 'ai' : 'user'
      })
      log(next.confirmed ? '确认' : '更新')
      return saved
    })
  }

  private writable(projectId: string, paperId: string, base: string) {
    if (this.abort.signal.aborted) throw appError(AppErrorCode.Interrupted, '工作区已关闭')
    this.ctx.requireActive(projectId)
    const handle = this.ctx.project(projectId)
    requireLinked(handle.db, projectId, paperId)
    return { handle, columns: checkLayout(handle.db, base) }
  }

  async suggest({ projectId, paperIds, language = 'zh' }: LiteratureCommands['literature.matrix.suggest']['req']) {
    this.ctx.requireActive(projectId)
    if (!paperIds.length || paperIds.length > 50) throw appError(AppErrorCode.InvalidArgument, '请选择 1–50 篇文献')
    const ids = [...new Set(paperIds)]
    const { db } = this.ctx.project(projectId)
    const current = layout(db)
    if (current.columns.length >= 40) throw appError(AppErrorCode.InvalidArgument, '最多可设置 40 列')
    for (const id of ids) requireLinked(db, projectId, id)
    if (!this.ai) throw appError(AppErrorCode.AiUnavailable, '请先配置 AI 对话模型')
    const { signal } = this.abort
    const budget = Math.min(1600, Math.floor(24000 / ids.length))
    const papers = []
    for (const id of ids) {
      const row = projectRow(this.ctx, projectId, id)
      const source = await comparisonPaper(this.ctx, row, this.parser, budget, signal)
      if (source.title || source.excerpt) papers.push(source)
    }
    if (!papers.length) throw appError(AppErrorCode.InvalidArgument, '所选文献没有可用的标题、摘要或正文')
    signal.throwIfAborted()
    this.ctx.requireActive(projectId)
    for (const id of ids) requireLinked(db, projectId, id)
    const suggestions = await suggestFields(this.ai, papers, current.columns, language, signal)
    signal.throwIfAborted()
    checkLayout(db, current.base)
    return { ...current, suggestions }
  }

  async extract({ projectId, paperId, base, columnIds, includeNotes }: ExtractCommand['req']): Promise<ExtractCommand['res']> {
    const { handle, columns } = this.writable(projectId, paperId, base)
    const before = new Map(cellReader(handle.db, projectId)(paperId).map(cell => [cell.columnId, cell]))
    const selected = columns.filter(c => columnIds.includes(c.id))
    if (!selected.length || selected.length !== columnIds.length) {
      throw appError(AppErrorCode.InvalidArgument, '请选择有效的对比列')
    }
    const fields = selected.filter(c => {
      const cell = before.get(c.id)
      return !cell || (cell.origin === 'ai' && !cell.confirmed)
    })
    if (!fields.length) return { outcome: 'protected', cells: [] }
    if (!this.ai) throw appError(AppErrorCode.AiUnavailable, '请先配置 AI 对话模型')
    const paper = projectRow(this.ctx, projectId, paperId)
    const sources = await matrixSources(this.ctx, projectId, paper, this.parser, includeNotes, this.abort.signal)
    if (!sources.passages.length) return { outcome: 'no_text', cells: [] }

    // Keep database transactions short. Recheck permissions before sending and again before committing.
    this.writable(projectId, paperId, base)
    const drafts = await extractFields(this.ai, fields, sources, this.abort.signal)
    const latest = this.writable(projectId, paperId, base)
    const currentPaper = projectRow(this.ctx, projectId, paperId)
    if (currentPaper.fileHash !== paper.fileHash || currentPaper.metadata !== paper.metadata) {
      throw appError(AppErrorCode.Conflict, '文献内容已变更，请重新提取')
    }
    const cells = this.ctx.inTx(latest.handle, () => {
      const { db } = latest.handle
      const now = new Map(cellReader(db, projectId)(paperId).map(cell => [cell.columnId, cell.revision]))
      const saved: MatrixCell[] = []
      for (const [columnId, draft] of drafts) {
        if (now.get(columnId) !== before.get(columnId)?.revision) continue
        saved.push(store(db, projectId, paperId, {
          ...draft, ...(draft.page && paper.revisionId ? { revisionId:paper.revisionId } : {}), columnId, revision: newId(this.ctx.clock), origin: 'ai'
        }))
      }
      if (saved.length) {
        const title = paperMetadataOf(currentPaper).title
        this.ctx.events.emit(latest.handle, {
          type: 'ai.analysis_completed', entityType: 'paper', entityId: paperId, actor: 'ai',
          new: { matrix_fields: saved.length },
          summary: '生成 ' + saved.length + ' 个待核实的文献对比结果' + (title ? ' · ' + title : '')
        })
      }
      return saved
    })
    return { outcome: cells.length ? 'saved' : 'protected', cells }
  }
}
