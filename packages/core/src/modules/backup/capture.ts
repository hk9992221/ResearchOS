import { verifyPaperReferences } from '../literature/library/integrity'
import { createHash } from 'node:crypto'
import * as fs from 'node:fs'
import * as path from 'node:path'

import { TARGET_VERSIONS } from '../../db/bands'
import { openConnection, openDb, type Db, type DbKind } from '../../db/open'
import type { WorkspaceManager } from '../../workspace'
import { ProjectHandle } from '../../workspace/handle'
import { Paths } from '../../paths'
import { NotesModule } from '../notes'
import { readMarker } from '../../workspace/marker'

const globalPrivate = [
  'mcp_confirmation', 'mcp_job', 'mcp_client', 'mcp_idempotency', 'plugin_watched_dirs',
  'plugin_kv', 'plugins', 'plugin_registries', 'role_assignments', 'provider_models',
  'providers', 'paper_index_jobs'
]

export function managed(name: string): string {
  if (name.length > 2048 || !/^(?:\.researchos|global\.db|library\/papers\/.+|projects\/[a-zA-Z0-9_-]+\/(?:project\.db|(?:notes|attachments)\/.+))$/u.test(name) ||
    name.split('/').some(part => !part || part.length > 255 || /[\\:*?"<>|\x00-\x1f]|[. ]$|^(?:con|prn|aux|nul|com\d|lpt\d)(?:\.|$)/iu.test(part))) {
    throw Error('Unsafe backup path')
  }
  return name
}

export function requireSpace(dir: string, bytes: number): void {
  const stats = fs.statfsSync(dir)
  if (stats.bavail * stats.bsize < bytes + 16 * 1024 * 1024) throw Error('Insufficient free space')
}

export function shaFile(file: string): string {
  const fd = fs.openSync(file, 'r')
  const hash = createHash('sha256')
  try {
    const buf = Buffer.allocUnsafe(1024 * 1024)
    for (;;) {
      const n = fs.readSync(fd, buf)
      if (!n) return hash.digest('hex')
      hash.update(buf.subarray(0, n))
    }
  } finally { fs.closeSync(fd) }
}

function checkDb(db: Db, kind: DbKind): void {
  const version = db.prepare('SELECT max(version) FROM schema_migrations').pluck().get() as number
  if (!version || version > TARGET_VERSIONS[kind]) throw Error('Unsupported database version')
  if (db.pragma('integrity_check', { simple: true }) !== 'ok' || (db.pragma('foreign_key_check') as unknown[]).length) {
    throw Error('Backup database integrity check failed')
  }
}

function cleanCopy(file: string, kind: DbKind): void {
  const opened = openDb(file, kind, { skipBackup: true })
  const { db } = opened
  try {
    checkDb(db, kind)
    db.pragma('secure_delete = ON')
    for (const table of kind === 'global' ? globalPrivate : ['index_jobs', 'paper_reading_jobs']) {
      db.exec('DELETE FROM ' + table)
    }
    if (kind === 'global') {
      db.exec("DELETE FROM settings WHERE key NOT IN ('weekly.week_start_day', 'weekly.max_digest_events', 'weekly.default_period', 'weekly.timezone', 'weekly.skills', 'weekly.skill_default')")
    } else {
      db.exec("DELETE FROM project_settings WHERE key NOT IN ('research.sessions')")
    }
    db.exec('VACUUM')
    checkDb(db, kind)
  } finally { opened.close() }
}

function readDb<T>(file: string, visit: (db: Db) => T): T {
  const { db } = openConnection(file, { readonly: true })
  try { return visit(db) } finally { db.close() }
}

type FileRef = { file_path: string; file_hash: string | null }

export function verifyWorkspace(root: string): void {
  if (readMarker(root).state !== 'present') throw Error('Invalid workspace marker')
  function validateFile(ref: FileRef, prefix: string): void {
    const name = managed(ref.file_path)
    if (!name.startsWith(prefix)) throw Error('Invalid managed file reference')
    const file = path.join(root, name)
    if (!fs.existsSync(file) || (ref.file_hash && shaFile(file) !== ref.file_hash)) {
      throw Error('Missing or changed managed content')
    }
  }
  readDb(path.join(root, 'global.db'), global => {
    checkDb(global, 'global')
    const papers = new Set(global.prepare('SELECT id FROM papers').pluck().all())
    for (const row of global.prepare("SELECT file_path, file_hash FROM papers WHERE COALESCE(file_path,'') <> ''").all() as FileRef[]) {
      validateFile(row, 'library/papers/')
    }
    for (const id of global.prepare('SELECT id FROM projects').pluck().all() as string[]) {
      const rel = managed('projects/' + id + '/project.db')
      readDb(path.join(root, rel), db => {
        checkDb(db, 'project')
        const notes = NotesModule.forProject(new ProjectHandle(id, db, new Paths(root)), { globalDb: global })
        for (const row of db.prepare('SELECT id, file_path, file_hash FROM notes').all() as Array<FileRef & { id: string }>) {
          validateFile(row, 'projects/' + id + '/notes/')
          if (notes.checkAttachmentReferences(row.id).some((issue) => issue.kind === 'missing_reference')) {
            throw Error('Missing or changed managed content')
          }
        }
        if (db.prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='paper_attachments'").get()) {
          verifyPaperReferences(db)
          const paths = new Paths(root)
          const rows = db.prepare('SELECT DISTINCT a.kind,r.file_hash FROM paper_attachments a JOIN paper_attachment_revisions r ON a.id=r.attachment_id')
            .all() as { kind: string; file_hash: string }[]
          for (const item of rows) validateFile({
            file_path: paths.paperObject(id, item.file_hash, item.kind), file_hash: item.file_hash
          }, 'projects/' + id + '/attachments/papers/')
        }
        for (const row of db.prepare('SELECT project_id, paper_id FROM project_papers').all() as { project_id: string; paper_id: string }[]) {
          if (row.project_id !== id || !papers.has(row.paper_id)) throw Error('Unresolved paper reference')
        }
      })
    }
  })
}

function fingerprint(root: string, projects: string[]): Map<string, string> {
  const entries = new Map<string, string>()
  function walk(name: string, optional = false): void {
    const file = path.join(root, name)
    const stat = fs.lstatSync(file, { throwIfNoEntry: false, bigint: true })
    if (!stat && optional) return
    if (!stat || stat.isSymbolicLink() || (!stat.isFile() && !stat.isDirectory()) ||
        path.relative(root, fs.realpathSync(file)) !== path.normalize(name)) throw Error('Missing or unsafe workspace file')
    if (stat.isDirectory()) {
      for (const child of fs.readdirSync(file).sort()) walk(name + '/' + child)
      return
    }
    entries.set(managed(name), [stat.size, stat.ino, stat.mtimeNs, stat.ctimeNs].join(':'))
  }
  walk('.researchos')
  walk('global.db')
  walk('library/papers', true)
  for (const id of projects) {
    const base = 'projects/' + id
    walk(managed(base + '/project.db'))
    walk(base + '/notes', true)
    walk(base + '/attachments', true)
  }
  return entries
}

// No await inside capture. Independent SQLite connections hold writer reservations
// until all DB copies and managed files have been collected, including WAL content.
export function capture(manager: WorkspaceManager, dest: string): string[] {
  const release = manager.workspaceLock.tryAcquire()
  if (!release) throw Error('Workspace busy')
  const pending: Db[] = []
  const databases = new Map<string, DbKind>([['global.db', 'global']])
  function reserve(name: string): Db {
    const file = path.join(manager.root, name)
    if (path.relative(manager.root, fs.realpathSync(file)) !== path.normalize(name)) throw Error('Unsafe database path')
    const { db } = openConnection(file, { fileMustExist: true })
    pending.push(db)
    db.pragma('busy_timeout = 100')
    db.exec('BEGIN IMMEDIATE')
    return db
  }
  try {
    const global = reserve('global.db')
    const ids = global.prepare('SELECT id FROM projects ORDER BY id').pluck().all() as string[]
    for (const id of ids) {
      const name = managed('projects/' + id + '/project.db')
      reserve(name)
      databases.set(name, 'project')
    }
    const before = fingerprint(manager.root, ids)
    let bytes = 0
    for (const name of before.keys()) bytes += fs.statSync(path.join(manager.root, name)).size
    requireSpace(dest, bytes * 2)
    for (const name of before.keys()) {
      const from = path.join(manager.root, name)
      const to = path.join(dest, name)
      fs.mkdirSync(path.dirname(to), { recursive: true })
      const kind = databases.get(name)
      if (kind) readDb(from, db => db.prepare('VACUUM INTO ?').run(to))
      else fs.copyFileSync(from, to, fs.constants.COPYFILE_EXCL)
    }
    const after = fingerprint(manager.root, ids)
    if (before.size !== after.size || [...before].some(([name, stamp]) => after.get(name) !== stamp)) {
      throw Error('Workspace changed during capture')
    }
    return [...before.keys()]
  } finally {
    try { for (const db of pending) db.close() } finally { release() }
  }
}

export function prepareCopy(root: string, files: string[]): void {
  for (const name of files) {
    if (name === 'global.db' || /^projects\/[^/]+\/project\.db$/u.test(name)) {
      cleanCopy(path.join(root, name), name === 'global.db' ? 'global' : 'project')
    }
  }
  verifyWorkspace(root)
}
