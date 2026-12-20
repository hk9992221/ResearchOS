import { useState } from 'react'
import { Settings } from 'lucide-react'

import type { PluginActivationMode, PluginInfo } from '@researchos/shared'

import { Button, Mono, Table } from '../../design/components'
import { useT } from '../../i18n'
import { PluginSettingsDialog, PluginSwitch } from './PluginSettingsDialog'
import styles from './PluginManagerPage.module.css'

export interface InstalledPluginsViewProps {
  readonly plugins: readonly PluginInfo[]
  readonly busy: string | null
  readonly onActivation: (plugin: PluginInfo, mode: PluginActivationMode, confirmBackground: boolean) => void
  readonly onEnable: (plugin: PluginInfo) => void
  readonly onDisable: (plugin: PluginInfo) => void
  readonly onPermissions: (plugin: PluginInfo) => void
  readonly onUninstall: (plugin: PluginInfo) => void
  readonly onUpdate: (plugin: PluginInfo) => void
  readonly onAutoUpdate: (plugin: PluginInfo, enabled: boolean) => void
  readonly onCheckUpdates: (plugin: PluginInfo) => void
  readonly error?: string | null
}

export function InstalledPluginsView(props: InstalledPluginsViewProps): JSX.Element {
  const t = useT()
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const selected = props.plugins.find(plugin => plugin.id === selectedId)
  const busy = props.busy !== null
  return (
    <div className={styles.installed}>
      <Table
        label={t('pages.plugins.tab_installed')}
        columns={[
          t('pages.plugins.col_plugin'),
          t('pages.plugins.col_status'),
          t('pages.plugins.col_version'),
          t('pages.plugins.col_actions')
        ]}
      >
        {props.plugins.map(plugin => (
          <tr key={plugin.id}>
            <td>
              <span className={styles.pluginName}>{plugin.name}</span>
              {plugin.lastError !== null && (
                <p className={styles.rowError}>
                  {t('pages.plugins.last_error')} · {plugin.lastError}
                </p>
              )}
            </td>
            <td>
              <PluginSwitch
                label={t('pages.plugins.toggle_for', { name: plugin.name })}
                checked={plugin.enabled}
                disabled={busy}
                onChange={enabled => enabled ? props.onEnable(plugin) : props.onDisable(plugin)}
              />
            </td>
            <td><Mono>{plugin.version}</Mono></td>
            <td>
              <Button size="sm" icon={Settings} aria-haspopup="dialog"
                aria-label={t('pages.plugins.settings_for', { name: plugin.name })}
                disabled={busy} onClick={() => setSelectedId(plugin.id)}>
                {t('pages.plugins.settings')}
              </Button>
            </td>
          </tr>
        ))}
      </Table>
      {selected && (
        <PluginSettingsDialog key={selected.id + ':' + selected.version}
          plugin={selected} actions={props} onClose={() => setSelectedId(null)} />
      )}
    </div>
  )
}
