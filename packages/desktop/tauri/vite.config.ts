import { cpSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import react from '@vitejs/plugin-react'
import { defineConfig, type Plugin } from 'vite'

// A dedicated entry: the Electron build keeps its own config, and this one only
// has to produce the static tree Tauri packages. `base: './'` because the
// window loads the bundle through the Tauri asset protocol, not an origin.
const sharedSource = fileURLToPath(new URL('../../shared/src/index.ts', import.meta.url))
// `native/tauri.conf.json` sets `build.frontendDist` to `out/tauri/ui`; a real
// build writes directly to the directory embedded by the native application.
const outDir = fileURLToPath(new URL('../../../out/tauri/ui', import.meta.url))

/**
 * pdf.js 6 loads its JBIG2/JPEG-2000 decoders, CJK CMaps, standard fonts and
 * ICC profiles as separate files next to `document.baseURI` (see
 * `PdfCanvas.tsx`: `pdfjs/wasm/`, `pdfjs/cmaps/`). Tauri serves the built
 * bundle from the asset protocol, so they must be part of the output; a
 * `file://`-style lookup of `node_modules` never happens at runtime.
 */
const PDFJS_ASSET_KINDS = ['wasm', 'cmaps', 'standard_fonts', 'iccs'] as const

/**
 * A2-owned renderer code builds `ros-asset://workspace/…` URLs (Electron's
 * protocol). WebView2 can only intercept `http://ros-asset.localhost/…`, so the
 * Tauri bundle rewrites the prefix at build time; the Electron build keeps its
 * original URLs. This is a build-time adapter, not a runtime monkey patch.
 */
function rosAssetLocalhost(): Plugin {
  return {
    name: 'researchos:ros-asset-localhost',
    apply: 'build',
    enforce: 'pre',
    transform(code, id) {
      const normalized = id.replace(/\\/gu, '/')
      if (!normalized.includes('/packages/desktop/src/renderer/')) return null
      if (normalized.endsWith('/plugins/bridge.ts')) {
        const origin = process.platform === 'win32' ? 'http://ros-plugin.localhost/' : 'ros-plugin://localhost/'
        return { code: code.split('plugin://').join(origin), map: null }
      }
      if (process.platform !== 'win32' || !code.includes('ros-asset://workspace/')) return null
      return {
        code: code.split('ros-asset://workspace/').join('http://ros-asset.localhost/workspace/'),
        map: null
      }
    }
  }
}

function pdfjsAssets(): Plugin {
  const packageRoot = (): string => {
    const require = createRequire(import.meta.url)
    return dirname(require.resolve('pdfjs-dist/package.json'))
  }

  return {
    name: 'researchos:pdfjs-assets',
    apply: 'build',
    closeBundle() {
      const source = packageRoot()
      for (const kind of PDFJS_ASSET_KINDS) {
        cpSync(join(source, kind), join(outDir, 'pdfjs', kind), { recursive: true })
      }
    }
  }
}

export default defineConfig({
  root: fileURLToPath(new URL('.', import.meta.url)),
  base: './',
  plugins: [rosAssetLocalhost(), react(), pdfjsAssets()],
  resolve: {
    alias: {
      '@researchos/shared': sharedSource
    }
  },
  build: {
    outDir,
    emptyOutDir: true,
    // WebView2/WebKitGTK ship modern Chromium; no legacy transpilation needed.
    target: 'chrome110',
    sourcemap: false
  },
  server: {
    port: 5273,
    strictPort: true
  }
})
