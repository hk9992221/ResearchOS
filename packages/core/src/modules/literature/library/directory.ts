import { createHash } from 'node:crypto'
import { lstat, open, readdir, realpath } from 'node:fs/promises'
import * as path from 'node:path'

import { isAppError, type ImportOutcome, type ImportReport } from '@researchos/shared'
import { appError, AppErrorCode } from '../../../errors'
import { newId } from '../../../ids'
import type { LiteratureContext } from '../context'
import { ensureFolder, requireFolder } from './folders'
import { discardNewCopy, importReport, linkImported } from './import'

const LOCAL = 'local'

function inside(root: string, entry: string): boolean {
  const relative = path.relative(root, entry)
  return !path.isAbsolute(relative) && relative !== '..' && !relative.startsWith('..' + path.sep)
}

function failed(key: string, error: unknown, actor: 'user' | 'mcp'): ImportOutcome {
  const message = error instanceof Error ? error.message : String(error)
  return {
    libraryId: LOCAL, key, paperId: null, status: 'failed', warnings: [],
    error: actor === 'mcp' && !isAppError(error) ? '读取或复制失败，请检查文件和权限' : message
  }
}

// Hash asynchronously before copying so repeated imports need no temporary disk space.
async function fingerprint(file: string) {
  if (path.relative(file, await realpath(file)) !== '' || !(await lstat(file)).isFile()) {
    throw appError(AppErrorCode.InvalidArgument, '只支持普通 PDF 文件')
  }
  const input = await open(file, 'r')
  try {
    const header = Buffer.alloc(1024)
    const { bytesRead } = await input.read(header, 0, header.length, 0)
    if (!header.subarray(0, bytesRead).includes('%PDF-')) {
      throw appError(AppErrorCode.InvalidArgument, '缺少 PDF 文件头')
    }
    const hash = createHash('sha256')
    const { size } = await input.stat()
    for await (const chunk of input.createReadStream({ autoClose: false })) hash.update(chunk)
    return { hash: hash.digest('hex'), size }
  } finally {
    await input.close()
  }
}

export async function importFile(
  ctx: LiteratureContext, projectId: string, folderId: string, file: string, key: string,
  actor: 'user' | 'mcp', signal?: AbortSignal, enabled?: () => boolean
): Promise<ImportOutcome> {
  const { hash, size } = await fingerprint(file)
  signal?.throwIfAborted()
  if (enabled && !enabled()) throw appError(AppErrorCode.Conflict, '此目录已停止监控')
  ctx.requireActive(projectId)
  requireFolder(ctx.project(projectId).db, folderId)
  const { db } = ctx.global()
  const existing = db.prepare(
    `SELECT id, zotero_library_id AS libraryId, zotero_key AS key FROM papers WHERE file_hash = ?
       ORDER BY (zotero_library_id = 'local') DESC, imported_at, id LIMIT 1`
  ).get(hash) as { id: string; libraryId: string; key: string } | undefined
  const id = existing?.id ?? newId(ctx.clock)
  const title = path.basename(file, path.extname(file))
  const item = { title, libraryId: existing?.libraryId ?? LOCAL, key: existing?.key ?? hash }
  if (!existing || ctx.files.missing(id)) {
    const stored = ctx.files.store(id, file, size)
    try {
      if (stored.hash !== hash) throw appError(AppErrorCode.Conflict, '文件已更改，请重新导入')
      const now = ctx.now()
      if (existing) {
        db.prepare(`UPDATE papers SET file_path = ?, file_size = ?, file_state = 'ok', updated_at = ? WHERE id = ?`)
          .run(stored.relativePath, stored.size, now, id)
      } else {
        db.prepare(`INSERT INTO papers(id, zotero_library_id, zotero_key, metadata, file_path,
          file_hash, file_size, imported_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`)
          .run(id, LOCAL, hash, JSON.stringify({ title, itemType: 'document' }),
            stored.relativePath, hash, stored.size, now, now)
      }
    } catch (error) {
      ctx.files.remove(id)
      throw error
    }
  }
  try {
    return { ...linkImported(ctx, projectId, item, id, hash, actor, [folderId], !existing), key }
  } catch (error) {
    if (!existing) discardNewCopy(ctx, projectId, id)
    throw error
  }
}

export async function importDirectory(
  ctx: LiteratureContext,
  projectId: string,
  parentId: string | null,
  directory: string,
  progress: (percent: number, stage: string) => void,
  actor: 'user' | 'mcp' = 'user',
  signal?: AbortSignal
): Promise<ImportReport> {
  const root = await realpath(directory)
  const managed = path.join(ctx.workspace.paths.root, 'library', 'papers')
  const projectStorage = path.join(ctx.workspace.paths.root,'projects')
  const internal = (entry:string) => inside(managed,entry) || (inside(projectStorage,entry) &&
    /^[^\\/]+[\\/]attachments[\\/]papers(?:[\\/]|$)/iu.test(path.relative(projectStorage,entry)))
  if (internal(root) || !(await lstat(root)).isDirectory() || !path.basename(root)) {
    throw appError(AppErrorCode.InvalidArgument, '请选择独立的文献目录')
  }
  const outcomes: ImportOutcome[] = []
  const files: Array<{ file: string; folderId: string }> = []
  const queue = [{ dir: root, parentId }]
  let rootFolderId: string | undefined
  let folderCount = 0
  // Register a directory before its children, including directories with no PDFs.
  for (const { dir, parentId: parent } of queue) {
    signal?.throwIfAborted()
    try {
      if (path.relative(dir, await realpath(dir)) !== '') continue
      const entries = await readdir(dir, { withFileTypes: true })
      signal?.throwIfAborted()
      ctx.requireActive(projectId)
      const handle = ctx.project(projectId)
      const id = ctx.inTx(handle, () => ensureFolder(ctx, handle.db, parent, path.basename(dir)))
      rootFolderId ??= id
      folderCount++
      for (const entry of entries) {
        if (entry.isSymbolicLink()) continue
        const file = path.join(dir, entry.name)
        if (entry.isDirectory()) {
          if (!internal(file)) queue.push({ dir: file, parentId: id })
        } else if (entry.isFile() && /\.pdf$/iu.test(entry.name)) {
          files.push({ file, folderId: id })
        }
      }
    } catch (error) {
      signal?.throwIfAborted()
      if (dir === root) throw error
      outcomes.push(failed(path.relative(root, dir), error, actor))
    }
  }
  for (const [index, { file, folderId }] of files.entries()) {
    signal?.throwIfAborted()
    ctx.requireActive(projectId)
    const key = path.relative(root, file)
    try {
      outcomes.push(await importFile(ctx, projectId, folderId, file, key, actor, signal))
    } catch (error) {
      signal?.throwIfAborted()
      outcomes.push(failed(key, error, actor))
    }
    progress(Math.round((index + 1) * 100 / files.length), key)
  }
  return { ...importReport(outcomes), folderCount, rootFolderId }
}
