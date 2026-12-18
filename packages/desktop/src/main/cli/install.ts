import { createHash, randomUUID } from 'node:crypto'
import {
  chmodSync, existsSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, readFileSync,
  renameSync, rmSync, writeFileSync
} from 'node:fs'
import { join } from 'node:path'
import { AppError, AppErrorCode, type CliTarget } from '@researchos/shared'

interface Sources {
  home: string
  cli: string
  skill: string
}

const marker = '.researchos-install'

function conflict(): never {
  throw new AppError(AppErrorCode.Conflict, '同名 Skill 已存在或已被修改，未覆盖本地文件')
}

/** Hash the full installed tree, including additions. Do not follow links on upgrade. */
function fingerprint(root: string): string {
  const hash = createHash('sha256')
  const visit = (path: string) => {
    for (const entry of readdirSync(path, { withFileTypes: true }).sort((a, b) => a.name < b.name ? -1 : 1)) {
      if (path === root && entry.name === marker) continue
      const file = join(path, entry.name)
      if (entry.isDirectory()) {
        hash.update('dir:' + entry.name + '\0')
        visit(file)
        hash.update('end\0')
      } else if (entry.isFile()) {
        hash.update('file:' + entry.name + '\0')
        hash.update(createHash('sha256').update(readFileSync(file)).digest())
      } else conflict()
    }
  }
  visit(root)
  return hash.digest('hex')
}

/** Only fixed, bundled files can be installed. No destination comes from the renderer. */
export function installCli(target: CliTarget, port: number, sources: Sources) {
  const parent = join(sources.home, target === 'codex' ? '.agents' : '.claude', 'skills')
  const dest = join(parent, 'researchos')
  const script = join(dest, 'scripts', 'researchos.js')
  mkdirSync(parent, { recursive: true })
  const existing = lstatSync(dest, { throwIfNoEntry: false })
  if (existing) {
    const stamp = join(dest, marker)
    if (!existing.isDirectory() || !lstatSync(stamp, { throwIfNoEntry: false })?.isFile() ||
        readFileSync(stamp, 'utf8') !== fingerprint(dest)) conflict()
  }
  const stage = mkdtempSync(join(parent, '.researchos-stage-'))
  const backup = join(parent, '.researchos-backup-' + randomUUID())
  try {
    // Stage only bundled assets and fail before replacing a working copy if any are missing.
    mkdirSync(join(stage, 'agents'))
    mkdirSync(join(stage, 'references'))
    for (const file of [
      'SKILL.md', 'agents/openai.yaml', 'references/experiments.md', 'references/literature.md',
      'references/backup.md', 'references/search.md',
      'references/notes.md', 'references/projects.md', 'references/weekly.md', 'references/writing.md'
    ]) {
      writeFileSync(join(stage, file), readFileSync(join(sources.skill, file)))
    }
    const scripts = join(stage, 'scripts')
    mkdirSync(scripts, { recursive: true })
    for (const name of ['researchos.js', 'commands.js', 'client.js', 'writing.js']) {
      writeFileSync(join(scripts, name), readFileSync(join(sources.cli, name)))
    }
    writeFileSync(join(scripts, 'package.json'), JSON.stringify({ type: 'commonjs' }))
    writeFileSync(join(scripts, 'port'), String(port))
    if (process.platform === 'win32') {
      writeFileSync(join(scripts, 'researchos.cmd'), '@node "%~dp0researchos.js" %*\r\n')
    } else {
      const launcher = join(scripts, 'researchos')
      writeFileSync(launcher, '#!/bin/sh\nexec node "$(dirname "$0")/researchos.js" "$@"\n')
      chmodSync(launcher, 0o755)
    }
    writeFileSync(join(stage, marker), fingerprint(stage))
    if (existing) renameSync(dest, backup)
    try {
      renameSync(stage, dest)
    } catch (error) {
      if (existing && !existsSync(dest)) renameSync(backup, dest)
      throw error
    }
    if (existing) rmSync(backup, { recursive: true })
    return { script }
  } finally {
    if (existsSync(stage)) rmSync(stage, { recursive: true, force: true })
  }
}
