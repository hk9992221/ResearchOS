import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { findPage, pageText, isAppError } from '@researchos/shared'
import { appError, AppErrorCode } from '../../errors'
import type { PdfParser } from '../search/types'
import type { LiteratureContext } from './context'
import { requireLinked } from './library/organization'
import { projectRow } from './library/query'
import { hashFile } from './library/files'

/** Reads only the managed copy linked to this project. Offsets match the reader. */
export class LiteraturePdfService {
  constructor(private readonly ctx: LiteratureContext, private readonly parser?: PdfParser) {}

  async pages(projectId: string, paperId: string, startPage: number, maxPages: number,
    signal: AbortSignal, expectedHash?: string) {
    requireLinked(this.ctx.project(projectId).db, projectId, paperId)
    const paper = projectRow(this.ctx, projectId, paperId)
    if (!paper.fileHash || paper.fileState !== 'ok') throw appError(AppErrorCode.NotFound, 'Paper has no available PDF')
    if (expectedHash && paper.fileHash !== expectedHash) throw appError(AppErrorCode.Conflict, 'PDF version changed')
    if (!this.parser?.textPages) throw appError(AppErrorCode.ExternalUnavailable, 'PDF reader unavailable')
    const target = this.ctx.files.stat(paperId, paper.filePath)
    if (target.size > 256 * 1024 * 1024) throw appError(AppErrorCode.LimitExceeded, 'PDF exceeds 256 MiB limit')
    const bytes = readFileSync(target.absolutePath)
    if (createHash('sha256').update(bytes).digest('hex') !== paper.fileHash) throw appError(AppErrorCode.Conflict, 'PDF bytes changed')
    try {
      const result = await this.parser.textPages(bytes, { startPage, maxPage: maxPages }, signal)
      requireLinked(this.ctx.project(projectId).db, projectId, paperId)
      if (projectRow(this.ctx, projectId, paperId).fileHash !== paper.fileHash || hashFile(target.absolutePath) !== paper.fileHash) throw appError(AppErrorCode.Conflict, 'PDF version changed')
      return { ...result, fileHash: paper.fileHash }
    } catch (cause) {
      // Preserve application and cancellation errors, wrap only parser failures.
      if (signal.aborted) throw appError(AppErrorCode.Interrupted, 'PDF reading canceled')
      if (isAppError(cause)) throw cause
      throw appError(AppErrorCode.ExternalUnavailable, 'PDF cannot be read', { cause })
    }
  }

  async find(projectId: string, paperId: string, query: string, startPage: number, maxPages: number,
    signal: AbortSignal, expectedHash?: string) {
    const result = await this.pages(projectId, paperId, startPage, maxPages, signal, expectedHash)
    const pages = result.pages.map(({ pageNo, runs }) => {
      if (runs === null) return { page_no: pageNo, status: 'failed', hits: [] }
      const text = pageText(runs)
      const raw = Array.from(text.raw)
      return { page_no: pageNo, status: text.normalized.trim() ? 'readable' : 'empty',
        hits: findPage(text, query, pageNo).map(hit => ({
          char_start: hit.start, char_end: hit.end, quote: raw.slice(hit.start, hit.end).join(''), context: hit.context
        })) }
    })
    return { paper_id: paperId, file_hash: result.fileHash, page_count: result.pageCount, pages,
      next_page: startPage + maxPages <= result.pageCount ? startPage + maxPages : null }
  }

  async verify(projectId: string, paperId: string, fileHash: string, page: number, start: number,
    end: number, quote: string, signal: AbortSignal) {
    const result = await this.pages(projectId, paperId, page, 1, signal, fileHash)
    const runs = result.pages[0]?.runs
    if (!runs) throw appError(AppErrorCode.InvalidArgument, 'PDF page unavailable')
    const raw = Array.from(pageText(runs).raw)
    if (end <= start || end > raw.length || raw.slice(start, end).join('') !== quote) {
      throw appError(AppErrorCode.Conflict, 'PDF text range does not match the quote')
    }
  }
}
