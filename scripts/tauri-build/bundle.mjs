// Stage only the formats used by the in-app release checker.
import { execFileSync } from 'node:child_process'
import { copyFileSync, mkdirSync, readFileSync, readdirSync, statSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../../', import.meta.url))
const config = name => JSON.parse(readFileSync(join(root, name), 'utf8'))
const { version } = config('package.json')
if (config('native/tauri.conf.json').version !== version) throw new Error('Application version mismatch')
const names = config('scripts/release-assets.json')[process.platform + '-' + process.arch]
if (!names) throw new Error('No release format for this platform')
const target = join(root, 'out', 'tauri', 'target')
const native = join(target, 'release')
const output = join(native, 'bundle')
const release = join(root, 'release')
const kinds = { win32: 'nsis', darwin: 'app,dmg', linux: 'deb,rpm,appimage' }
const cli = ['exec', '--yes', '--package=@tauri-apps/cli@2.12.4', '--', 'tauri', 'bundle', '--bundles', kinds[process.platform]]
// All arguments are fixed literals. Windows ships npm as a command file.
execFileSync('npm', cli, {
  cwd: join(root, 'native'), env: { ...process.env, CARGO_TARGET_DIR: target },
  shell: process.platform === 'win32', stdio: 'inherit', windowsHide: true
})

function artifact(kind, extension) {
  const dir = join(output, kind)
  const candidates = readdirSync(dir).filter(name =>
    name.endsWith(extension) && (extension === '.app' || name.includes('_' + version + '_') || name.includes('-' + version + '-'))
  )
  if (candidates.length !== 1) throw new Error('Expected one ' + extension + ' artifact for ' + version + ' in ' + dir)
  return join(dir, candidates[0])
}
mkdirSync(release, { recursive: true })
for (const suffix of names) {
  const destination = join(release, 'ResearchOS-' + version + '-' + suffix)
  if (suffix.endsWith('.zip')) {
    const app = artifact('macos', '.app')
    execFileSync('ditto', ['-c', '-k', '--keepParent', app, destination], { stdio: 'inherit' })
  } else {
    const ext = suffix.slice(suffix.lastIndexOf('.'))
    const kind = ext === '.exe' ? 'nsis' : ext.substring(1).toLowerCase()
    const file = suffix.endsWith('-portable.exe')
      ? join(native, 'researchos-native.exe')
      : artifact(kind, ext)
    copyFileSync(file, destination)
  }
  if (statSync(destination).size < 1_000_000) throw new Error('Invalid bundle ' + destination)
  console.log('Built ' + destination)
}
