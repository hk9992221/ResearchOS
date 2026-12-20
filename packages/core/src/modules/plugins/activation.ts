import type { PluginActivationEvent, PluginActivationMode, PluginManifest } from '@researchos/shared'

import type { SettingsStore } from '../../settings'

/** Both desktop hosts use the same workspace key. Hex preserves ids with repeated dots. */
export function activationKey(id: string): string {
  return 'plugins.activation.p' + Buffer.from(id).toString('hex')
}

export interface ActivationPolicy {
  mode: PluginActivationMode
  backgroundApproved: boolean
  workspace: boolean
}

export function activationPolicy(
  settings: SettingsStore,
  id: string,
  events: PluginManifest['activationEvents']
): ActivationPolicy {
  const value = settings.get(activationKey(id))
  const mode = value === 'workspace' || value === 'onDemand' ? value : 'developer'
  // Old packages started immediately after permission approval. Opting into the new
  // field never inherits that implicit approval, including on a silent upgrade.
  const backgroundApproved = mode === 'workspace' ||
    (mode === 'developer' && (events === undefined || value === 'approved'))
  const workspace = backgroundApproved &&
    (mode === 'workspace' || events === undefined || events.includes('onWorkspaceOpen'))
  return { mode, backgroundApproved, workspace }
}

export function matchesEntry(
  events: PluginActivationEvent[] | undefined,
  mode: PluginActivationMode,
  kind: 'panel' | 'command',
  id: string
): boolean {
  if (mode !== 'developer' || !events?.length) return true
  // A background-only plugin still has a manual fallback when approval is withheld.
  const manual = events.filter(event => event.startsWith('onPanel') || event.startsWith('onCommand'))
  const name = kind === 'panel' ? 'onPanel' : 'onCommand'
  return manual.length === 0 || manual.includes(name) || manual.includes(`${name}:${id}`)
}
