import { useState } from 'react'
import type { PluginActivationMode, PluginInfo } from '@researchos/shared'

import { Badge, Button, ConfirmDialog, Mono, SwitchField, Table, Toolbar } from '../../design/components'
import { useT } from '../../i18n'
import { provenanceKey } from './marketFormat'
import styles from './PluginManagerPage.module.css'

export interface InstalledPluginsViewProps {
  readonly plugins: readonly PluginInfo[]
  readonly busy: string | null
  readonly onActivation: (plugin: PluginInfo, mode: PluginActivationMode, confirmBackground: boolean) => void
  readonly onEnable: (plugin: PluginInfo) => void
  readonly onDisable: (plugin: PluginInfo) => void
  readonly onUninstall: (plugin: PluginInfo) => void
  readonly onUpdate: (plugin: PluginInfo) => void
  readonly onAutoUpdate: (plugin: PluginInfo, enabled: boolean) => void
  readonly onCheckUpdates: () => void
}

function wantsBackground(plugin: PluginInfo): boolean {
  return plugin.activationEvents === undefined ||
    plugin.activationEvents.some(event => event === 'onWorkspaceOpen' || event.startsWith('onEvent:'))
}

/** Installed view: version, provenance, auto-update and the pending upgrade. */
export function InstalledPluginsView({
  plugins,
  busy,
  onActivation,
  onEnable,
  onDisable,
  onUninstall,
  onUpdate,
  onAutoUpdate,
  onCheckUpdates
}: InstalledPluginsViewProps): JSX.Element {
  const t = useT()
  const [pending, setPending] = useState<{
    plugin: PluginInfo
    mode: PluginActivationMode | 'disable'
    background: boolean
  } | null>(null)

  function change(plugin: PluginInfo, mode: PluginActivationMode | 'disable'): void {
    const background = mode === 'workspace' || (mode === 'developer' && wantsBackground(plugin))
    const losesWatch = plugin.enabled && plugin.backgroundApproved && plugin.granted.includes('files.watch')
    if (background || losesWatch) {
      setPending({ plugin, mode, background })
    } else if (mode === 'disable') onDisable(plugin)
    else onActivation(plugin, mode, false)
  }
  return (
    <div className={styles.view}>
      <Toolbar label={t('pages.plugins.toolbar')}>
        <Button
          variant="secondary"
          onClick={onCheckUpdates}
          disabled={busy !== null}
          aria-busy={busy === 'check-updates'}
        >
          {t('pages.plugins.check_updates')}
        </Button>
      </Toolbar>
      <Table
        label={t('pages.plugins.tab_installed')}
        columns={[
          t('pages.plugins.col_plugin'),
          t('pages.plugins.col_version'),
          t('pages.plugins.col_source'),
          t('pages.plugins.activation'),
          t('pages.plugins.auto_update'),
          t('pages.plugins.col_actions')
        ]}
      >
        {plugins.map((plugin) => (
          <tr key={plugin.id}>
            <td>
              <div className={styles.nameCell}>
                <span className={styles.pluginName}>{plugin.name}</span>
                <Mono>{plugin.id}</Mono>
                <Badge tone={plugin.enabled ? 'success' : 'neutral'}>
                  {plugin.enabled
                    ? t('pages.plugins.state_enabled')
                    : t('pages.plugins.state_disabled')}
                </Badge>
              </div>
              {plugin.lastError !== null && (
                <p className={styles.rowError}>
                  {t('pages.plugins.last_error')}: {plugin.lastError}
                </p>
              )}
            </td>
            <td>
              <Mono>{plugin.version}</Mono>
            </td>
            <td>
              <Badge
                tone={
                  plugin.sourceType === 'registry'
                    ? 'success'
                    : plugin.sourceType === 'github'
                      ? 'info'
                      : 'neutral'
                }
              >
                {t(provenanceKey(plugin.sourceType))}
              </Badge>
            </td>
            <td>
              <select
                aria-label={t('pages.plugins.activation_for', { name: plugin.name })}
                className={styles.activation}
                value={plugin.activationMode ?? 'developer'}
                disabled={busy !== null}
                onChange={event => change(plugin, event.target.value as PluginActivationMode)}
              >
                <option value="developer">{t('pages.plugins.activation_developer')}</option>
                <option value="onDemand">{t('pages.plugins.activation_demand')}</option>
                <option value="workspace">{t('pages.plugins.activation_workspace')}</option>
              </select>
              {plugin.activationMode === 'developer' && !plugin.backgroundApproved && wantsBackground(plugin) && (
                <Button variant="secondary" size="sm" onClick={() => change(plugin, 'developer')} disabled={busy !== null}>
                  {t('pages.plugins.background_request')}
                </Button>
              )}
            </td>
            <td>
              {plugin.sourceType === 'local' ? (
                <span className={styles.muted}>—</span>
              ) : (
                <SwitchField
                  label={t('pages.plugins.auto_update')}
                  checked={plugin.autoUpdate}
                  disabled={busy !== null}
                  onChange={(enabled) => onAutoUpdate(plugin, enabled)}
                />
              )}
            </td>
            <td>
              <div className={styles.actions}>
                {plugin.enabled ? (
                  <Button variant="secondary" size="sm" onClick={() => change(plugin, 'disable')} disabled={busy !== null}>
                    {t('pages.plugins.disable')}
                  </Button>
                ) : (
                  <Button variant="primary" size="sm" onClick={() => onEnable(plugin)} disabled={busy !== null}>
                    {t('pages.plugins.enable')}
                  </Button>
                )}
                {plugin.availableVersion !== null && (
                  <Button
                    variant="primary"
                    size="sm"
                    onClick={() => onUpdate(plugin)}
                    disabled={busy !== null}
                  >
                    {t('pages.plugins.update')}
                  </Button>
                )}
                {plugin.availableVersion !== null && plugin.updateRequiresApproval && (
                  <Badge tone="warning">{t('pages.plugins.update_requires_approval')}</Badge>
                )}
                <Button variant="danger" size="sm" onClick={() => onUninstall(plugin)} disabled={busy !== null}>
                  {t('pages.plugins.uninstall')}
                </Button>
              </div>
            </td>
          </tr>
        ))}
      </Table>
      <ConfirmDialog
        open={pending !== null}
        title={t('pages.plugins.activation_for', { name: pending?.plugin.name ?? '' })}
        description={t(pending?.background ? 'pages.plugins.background_message' : 'pages.plugins.watch_warning')}
        confirmLabel={t(pending?.background ? 'pages.plugins.background_allow' : 'pages.plugins.watch_stop')}
        cancelLabel={t('pages.plugins.cancel')}
        busy={busy !== null}
        onCancel={() => setPending(null)}
        onConfirm={() => {
          if (!pending) return
          setPending(null)
          if (pending.mode === 'disable') onDisable(pending.plugin)
          else onActivation(pending.plugin, pending.mode, pending.background)
        }}
      />
    </div>
  )
}