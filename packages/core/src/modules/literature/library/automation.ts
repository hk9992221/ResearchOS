import { createHash, randomUUID } from 'node:crypto'
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs'
import { realpath, stat } from 'node:fs/promises'
import * as path from 'node:path'
import { watch, type FSWatcher } from 'chokidar'
import { z } from 'zod'
import type { LibrarySubscription, LibraryWatch, SubscriptionKind, SubscriptionDisposition, SubscriptionResult } from '@researchos/shared'
import { appError, AppErrorCode } from '../../../errors'
import { newId } from '../../../ids'
import { citation } from '../../../validation/literature'
import type { PdfParser } from '../../search/types'
import type { LiteratureContext } from '../context'
import { LibraryCatalog } from './catalog'
import { searchWorks } from './providers'
import { changeSubscriptionResult, mergeSubscriptionEntries, subscriptionIdentity, type StoredSubscriptionResult } from './subscriptions'
import { matchingPapers } from './query'
import { paperMetadataOf } from '../types'
import { ensureFolder } from './folders'
import { importFile } from './directory'

type Feed = LibrarySubscription & { projectId: string; attemptedAt?: number }
type Source = { projectId: string; id: string; path: string; error?: string }
const day = 86_400_000
const config = z.object({
  feeds: z.array(z.object({
    projectId: z.string(), id: z.string(), kind: z.enum(['keyword', 'author', 'journal']),
    value: z.string(), updatedAt: z.string().nullable(), entries: z.array(citation),
    attemptedAt: z.number().optional(), error: z.string().optional()
  })),
  sources: z.array(z.object({ projectId: z.string(), id: z.string(), path: z.string() })),
  records: z.array(z.object({ projectId: z.string(), id: z.string(), weak: z.boolean(), entry: citation,
    sources: z.array(z.object({ id: z.string(), kind: z.enum(['keyword', 'author', 'journal']), value: z.string(),
      firstSeen: z.string(), lastSeen: z.string() })), firstSeen: z.string(), lastSeen: z.string(),
    batch: z.number().int().positive(), read: z.boolean(), disposition: z.enum(['pending', 'later', 'ignored'])
  })).optional(),
  seen: z.record(z.string(), z.number().int().nonnegative()).optional()
})

export interface LibraryOptions {
  configPath?: string
  parser?: PdfParser
  changed?: (projectId: string) => void
}

function watchInfo(source: Source): LibraryWatch {
  return { id: source.id, name: path.basename(source.path), error: source.error }
}

/** Subscriptions and directory access are local grants. Never restore these from imported project data. */
export class LibraryService extends LibraryCatalog {
  private readonly local?: string
  private feeds: Feed[] = []
  private records: StoredSubscriptionResult[] = []
  private seen: Record<string, number> = {}
  private sources: Source[] = []
  private readonly running = new Map<string, FSWatcher>()
  private readonly waiting = new Map<string, () => void>()
  private readonly pending = new Map<string, Promise<LibrarySubscription>>()
  private timer?: NodeJS.Timeout
  private damaged = false

  constructor(ctx: LiteratureContext, private readonly options: LibraryOptions) {
    super(ctx, options.parser)
    if (!options.configPath) return
    const key = createHash('sha256').update(ctx.workspace.paths.root).digest('hex').slice(0, 24)
    this.local = path.join(path.dirname(options.configPath), 'libraries', key + '.json')
    if (existsSync(this.local)) {
      try {
        const saved = config.parse(JSON.parse(readFileSync(this.local, 'utf8')))
        this.feeds = saved.feeds
        this.sources = saved.sources
        this.records = saved.records ?? []
        this.seen = saved.seen ?? {}
        if (saved.records === undefined) {
          for (const feed of this.feeds) {
            this.records = mergeSubscriptionEntries(this.records, feed, feed.entries, feed.updatedAt ?? this.ctx.now())
          }
          for (const record of this.records) {
            this.seen[record.projectId] = Math.max(this.seen[record.projectId] ?? 0, record.batch)
          }
          this.save()
        }
      } catch {
        this.damaged = true
        return
      }
    }
    for (const source of this.sources) void this.start(source)
    this.schedule()
  }

  private save(feeds = this.feeds, sources = this.sources, records = this.records, seen = this.seen) {
    this.abort.signal.throwIfAborted()
    if (this.damaged) throw appError(AppErrorCode.ConfigCorrupt, '文献订阅配置损坏，原文件已保留')
    if (this.local) {
      mkdirSync(path.dirname(this.local), { recursive: true })
      const temp = this.local + '.' + randomUUID()
      writeFileSync(temp, JSON.stringify({ feeds, sources, records, seen }), { mode: 0o600, flag: 'wx' })
      renameSync(temp, this.local)
    }
    this.feeds = feeds
    this.sources = sources
    this.records = records
    this.seen = seen
  }

  close() {
    this.abort.abort()
    clearInterval(this.timer)
    for (const done of this.waiting.values()) done()
    for (const watcher of this.running.values()) void watcher.close()
    this.running.clear()
  }

  subscriptions(projectId: string): LibrarySubscription[] {
    this.ctx.requireProject(projectId)
    return this.feeds.filter(f => f.projectId === projectId)
      .map(({ id, kind, value, entries, updatedAt, error }) => ({ id, kind, value, entries, updatedAt, error }))
  }

  subscriptionResults(projectId: string): SubscriptionResult[] {
    this.ctx.requireProject(projectId)
    const linked = new Set<string>()
    for (const { row } of matchingPapers(this.ctx, { projectId })) {
      const meta = paperMetadataOf(row)
      linked.add(subscriptionIdentity({
        title: meta.title, authors: meta.creators.filter(c => !c.creatorType || c.creatorType === 'author')
          .map(c => c.name || [c.lastName, c.firstName].filter(Boolean).join(', ')),
        year: meta.year || undefined, doi: meta.doi, url: meta.url, venue: meta.publicationTitle
      }).id)
    }
    return this.records.filter(record => record.projectId === projectId)
      .map(({ projectId: _project, ...record }) => ({ ...record,
        imported: linked.has(record.id), isNew: record.batch > (this.seen[projectId] ?? 0)
      }))
  }

  subscriptionState(projectId: string, id: string, patch: { read?: boolean; disposition?: SubscriptionDisposition }) {
    this.ctx.requireActive(projectId)
    if (!this.records.some(record => record.projectId === projectId && record.id === id)) {
      throw appError(AppErrorCode.NotFound, '订阅结果不存在')
    }
    const value = { ...(patch.read !== undefined ? { read: patch.read } : {}),
      ...(patch.disposition !== undefined ? { disposition: patch.disposition } : {}) }
    this.save(this.feeds, this.sources, changeSubscriptionResult(this.records, projectId, id, value))
    return { updated: true }
  }

  subscriptionSeen(projectId: string, batch: number) {
    this.ctx.requireActive(projectId)
    const latest = this.records.reduce((maximum, record) => record.projectId === projectId ? Math.max(maximum, record.batch) : maximum, 0)
    const seen = Math.max(this.seen[projectId] ?? 0, Math.min(batch, latest))
    this.save(this.feeds, this.sources, this.records, { ...this.seen, [projectId]: seen })
    return { seen }
  }

  private schedule() {
    if (this.timer || !this.feeds.length) return
    const tick = async () => {
      for (const feed of this.feeds) {
        if (this.abort.signal.aborted) return
        if (Date.now() - (feed.attemptedAt ?? 0) < day) continue
        // Deleted or archived projects cannot trigger remote requests.
        try { await this.refreshFeed(feed.projectId, feed.id) } catch { continue }
      }
    }
    this.timer = setInterval(() => void tick(), 30 * 60_000)
    this.timer.unref()
    void tick()
  }

  async subscribe(projectId: string, kind: SubscriptionKind, value: string) {
    this.ctx.requireActive(projectId)
    if (this.feeds.some(f => f.projectId === projectId && f.kind === kind && f.value.toLowerCase() === value.toLowerCase())) {
      throw appError(AppErrorCode.Conflict, '已订阅此检索条件')
    }
    const id = newId(this.ctx.clock)
    this.save([...this.feeds, { projectId, id, kind, value, updatedAt: null, entries: [], attemptedAt: Date.now() }])
    this.schedule()
    await this.refreshFeed(projectId, id)
    return { id }
  }

  unsubscribe(projectId: string, id: string) {
    this.ctx.requireActive(projectId)
    const next = this.feeds.filter(f => f.id !== id || f.projectId !== projectId)
    if (next.length === this.feeds.length) return { deleted: false }
    this.save(next)
    if (!next.length) {
      clearInterval(this.timer)
      this.timer = undefined
    }
    return { deleted: true }
  }

  async refreshFeed(projectId: string, id: string): Promise<LibrarySubscription> {
    this.ctx.requireActive(projectId)
    const feed = this.feeds.find(f => f.projectId === projectId && f.id === id)
    if (!feed) throw appError(AppErrorCode.NotFound, '订阅不存在')
    const running = this.pending.get(id)
    if (running) return running
    const task = this.checkFeed(feed)
    this.pending.set(id, task)
    try { return await task } finally { this.pending.delete(id) }
  }

  private async checkFeed(feed: Feed) {
    const { kind, value, projectId } = feed
    const attempt = Date.now()
    const since = new Date(attempt - day * 90).toISOString().slice(0, 10)
    let next: Feed
    try {
      const results = await searchWorks({ kind, value, since, limit: 50 }, this.abort.signal)
      const entries = results.filter(item => citation.safeParse(item).success)
      next = { ...feed, entries, updatedAt: this.ctx.now(), error: undefined, attemptedAt: attempt }
    } catch (e) {
      next = { ...feed, attemptedAt: attempt, error: e instanceof Error ? e.message : '更新订阅失败' }
    }
    this.abort.signal.throwIfAborted()
    this.ctx.requireActive(projectId)
    if (!this.feeds.includes(feed)) throw appError(AppErrorCode.NotFound, '订阅已取消')
    const records = next.error ? this.records : mergeSubscriptionEntries(this.records, feed, next.entries, next.updatedAt ?? this.ctx.now())
    this.save(this.feeds.map(f => f === feed ? next : f), this.sources, records)
    this.options.changed?.(projectId)
    return next
  }

  watches(projectId: string) {
    this.ctx.requireProject(projectId)
    return this.sources.filter(source => source.projectId === projectId).map(watchInfo)
  }

  async watch(projectId: string, pick: () => Promise<string | null>) {
    this.ctx.requireActive(projectId)
    const selected = await pick()
    if (!selected) return null
    const folder = await realpath(selected)
    const root = await realpath(this.ctx.workspace.paths.root)
    const relative = path.relative(root, folder)
    if (!path.basename(folder) || (!path.isAbsolute(relative) && relative !== '..' && !relative.startsWith('..' + path.sep))
        || !(await stat(folder)).isDirectory()) {
      throw appError(AppErrorCode.InvalidArgument, '请选择工作区外的独立文献目录')
    }
    this.abort.signal.throwIfAborted()
    this.ctx.requireActive(projectId)
    const current = this.sources.find(s => s.projectId === projectId && path.relative(s.path, folder) === '')
    if (current) return watchInfo(current)
    const source: Source = { id: newId(this.ctx.clock), projectId, path: folder }
    this.save(this.feeds, [...this.sources, source])
    await this.start(source)
    return watchInfo(source)
  }

  private async start(source: Source) {
    const { projectId, id } = source
    try {
      this.ctx.requireProject(projectId)
      if (path.relative(await realpath(source.path), source.path) !== '') throw new Error()
      if (this.abort.signal.aborted || !this.sources.includes(source)) return
      const watcher = watch(source.path, {
        depth: 0, followSymlinks: false, ignoreInitial: true,
        awaitWriteFinish: { stabilityThreshold: 1200, pollInterval: 150 }
      })
      this.running.set(id, watcher)
      let queue = Promise.resolve()
      watcher.on('add', file => {
        if (!/\.pdf$/iu.test(file) || path.relative(source.path, path.dirname(file)) !== '') return
        queue = queue.then(async () => {
          if (this.running.get(id) !== watcher) return
          const inbox = this.write(projectId, db => ensureFolder(this.ctx, db, null, 'Inbox'))
          await importFile(this.ctx, projectId, inbox, file, path.basename(file), 'user', this.abort.signal, () =>
            this.running.get(id) === watcher)
          source.error = undefined
          this.options.changed?.(projectId)
        }).catch(() => { source.error = '无法导入 ' + path.basename(file) })
      })
      await new Promise<void>(resolve => {
        const done = () => { this.waiting.delete(id); resolve() }
        this.waiting.set(id, done)
        watcher.on('error', () => { source.error = '无法监控此目录'; done() })
        watcher.once('ready', done)
      })
    } catch {
      source.error = '监控目录不可用'
    }
  }

  async unwatch(projectId: string, id: string) {
    this.ctx.requireActive(projectId)
    const remaining = this.sources.filter(s => s.id !== id || s.projectId !== projectId)
    if (remaining.length === this.sources.length) return { deleted: false }
    this.save(this.feeds, remaining)
    const watcher = this.running.get(id)
    this.waiting.get(id)?.()
    this.running.delete(id)
    await watcher?.close()
    return { deleted: true }
  }
}
