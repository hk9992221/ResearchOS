/**
 * The one place that fixes the order "bridge first, React second".
 *
 * `I18nProvider` reads `window.researchos` in its mount effect and never
 * retries, so mounting before the bridge exists silently pins the session to
 * the localStorage language instead of the stored preference.
 */

import type { ReactElement } from 'react'

import { installBridge, type BridgeOptions } from './bridge'

export interface BootstrapDependencies {
  /** Test seam; production installs the real Tauri bridge. */
  readonly install?: (options?: BridgeOptions) => unknown
  readonly render: (element: ReactElement) => void
  readonly options?: BridgeOptions
}

/** bootstrapApp installs the bridge, then hands the tree to React. */
export function bootstrapApp(element: ReactElement, dependencies: BootstrapDependencies): void {
  const install = dependencies.install ?? installBridge
  install(dependencies.options)
  dependencies.render(element)
}
