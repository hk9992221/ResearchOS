import { useEffect, useState } from 'react'
import type { PluginActivationMode, PluginInfo, PluginSettingChange, PluginSettings } from '@researchos/shared'

import { Badge, Banner, Button, ConfirmDialog, Modal, Skeleton, TextInput } from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { pushToast } from '../../state/toasts'
import type { InstalledPluginsViewProps } from './InstalledPluginsView'
import styles from './PluginManagerPage.module.css'

export function PluginSwitch({ label, checked, disabled, onChange }: {
  label: string
  checked: boolean
  disabled: boolean
  onChange: (checked: boolean) => void
}): JSX.Element {
  return (
    <input type="checkbox" role="switch" className={styles.toggle} aria-label={label}
      checked={checked} disabled={disabled} onChange={event => onChange(event.target.checked)} />
  )
}

interface Props {
  plugin: PluginInfo
  actions: InstalledPluginsViewProps
  onClose: () => void
}

export function PluginSettingsDialog({ plugin, actions, onClose }: Props): JSX.Element {
  const t = useT()
  const [pending, setPending] = useState<{ mode: PluginActivationMode; background: boolean } | null>(null)
  const [values, setValues] = useState<PluginSettings | null>(null)
  const [draft, setDraft] = useState(new Map<string, PluginSettingChange>())
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [attempt, setAttempt] = useState(0)
  const fields = plugin.contributions?.settings ?? []
  const hasFields = fields.length > 0
  const mode = plugin.activationMode ?? 'developer'
  const wantsBackground = plugin.activationEvents === undefined ||
    plugin.activationEvents.some(event => event === 'onWorkspaceOpen' || event.startsWith('onEvent:'))
  const local = plugin.sourceType === 'local'
  const busy = saving || actions.busy !== null
  const title = t('pages.plugins.settings_for', { name: plugin.name })

  useEffect(() => {
    if (!hasFields) return
    let active = true
    setError(null)
    void ipc.invoke('plugins.settings.get', { pluginId: plugin.id }).then(
      data => { if (active) setValues(data) },
      () => { if (active) setError(t('pages.plugins.load_failed')) }
    )
    return () => { active = false }
  }, [plugin.id, hasFields, attempt, t])

  function edit(change: PluginSettingChange): void {
    const next = new Map(draft)
    const initial = values?.values[change.id] ?? (change.type === 'boolean' ? false : '')
    if (change.type === 'secret' ? change.value === '' : change.value === initial) next.delete(change.id)
    else next.set(change.id, change)
    setDraft(next)
  }

  async function save(): Promise<void> {
    if (draft.size === 0 || busy) return
    setSaving(true)
    setError(null)
    try {
      const result = await ipc.invoke('plugins.settings.update', {
        pluginId: plugin.id, changes: Array.from(draft.values())
      })
      setValues(result)
      setDraft(new Map())
      pushToast({ tone: 'success', title: t('pages.plugins.settings_saved') })
    } catch {
      // Keep credentials out of errors, toasts and the query cache.
      setError(t('pages.plugins.action_failed'))
    } finally {
      setSaving(false)
    }
  }

  function changeMode(next: PluginActivationMode): void {
    const background = next === 'workspace' || (next === 'developer' && wantsBackground)
    const losesWatch = plugin.enabled && plugin.backgroundApproved && plugin.granted.includes('files.watch')
    if (background || losesWatch) setPending({ mode: next, background })
    else actions.onActivation(plugin, next, false)
  }

  return (
    <>
      <Modal open title={title} onClose={() => { if (!busy && !pending) onClose() }}
        escapeCloses={!busy && !pending} width={480}
        footer={
          <>
            <Button className={styles.uninstall} variant="danger" disabled={busy}
              onClick={() => { onClose(); actions.onUninstall(plugin) }}>
              {t('pages.plugins.uninstall')}
            </Button>
            {plugin.permissions?.includes('network') && (
              <Button variant="ghost" disabled={busy || draft.size > 0}
                onClick={() => { onClose(); actions.onPermissions(plugin) }}>
                {t('pages.plugins.permissions')}
              </Button>
            )}
            <Button disabled={busy} onClick={onClose}>{t('pages.plugins.close')}</Button>
            {hasFields && (
              <Button variant="primary" disabled={busy || draft.size === 0} onClick={() => void save()}>
                {t('pages.plugins.settings_save')}
              </Button>
            )}
          </>
        }
      >
        <div className={styles.preferences}>
          <label className={styles.settingRow}>
            {t('pages.plugins.activation')}
            <select aria-label={t('pages.plugins.activation_for', { name: plugin.name })} className={styles.activation}
              value={mode} disabled={busy} onChange={event => changeMode(event.target.value as PluginActivationMode)}>
              <option value="developer">{t('pages.plugins.activation_developer')}</option>
              <option value="onDemand">{t('pages.plugins.activation_demand')}</option>
              <option value="workspace">{t('pages.plugins.activation_workspace')}</option>
            </select>
          </label>
          {mode === 'developer' && !plugin.backgroundApproved && wantsBackground && (
            <Button size="sm" disabled={busy} onClick={() => changeMode('developer')}>
              {t('pages.plugins.background_request')}
            </Button>
          )}
          {!local && (
            <label className={styles.settingRow}>
              {t('pages.plugins.auto_update')}
              <PluginSwitch label={t('pages.plugins.auto_update')} checked={plugin.autoUpdate}
                disabled={busy} onChange={enabled => actions.onAutoUpdate(plugin, enabled)} />
            </label>
          )}
          <div className={styles.settingRow}>
            <span>{t('pages.plugins.col_version')} {plugin.version}
              {!local && plugin.availableVersion && ' → ' + plugin.availableVersion}
            </span>
            {local || plugin.availableVersion ? (
              <Button variant={local ? 'secondary' : 'primary'} size="sm" disabled={busy || draft.size > 0}
                onClick={() => { onClose(); actions.onUpdate(plugin) }}>
                {t(local ? 'pages.plugins.update_zip' : 'pages.plugins.update')}
              </Button>
            ) : (
              <Button size="sm" disabled={busy || draft.size > 0} onClick={() => actions.onCheckUpdates(plugin)}>
                {t('pages.plugins.check_updates')}
              </Button>
            )}
          </div>
          {plugin.availableVersion && plugin.updateRequiresApproval && (
            <Badge tone="warning">{t('pages.plugins.update_requires_approval')}</Badge>
          )}
          {actions.error && <Banner tone="danger" title={t('pages.plugins.action_failed')}>{actions.error}</Banner>}
          {hasFields && (
            <section className={styles.customSettings} aria-label={t('pages.plugins.custom_settings')}>
              <strong>{t('pages.plugins.custom_settings')}</strong>
              {error && <Banner tone="danger" title={error}>
                {!values && <Button size="sm" onClick={() => setAttempt(attempt + 1)}>{t('pages.plugins.retry')}</Button>}
              </Banner>}
              {!values && !error && <Skeleton rows={2} />}
              {values && fields.map(field => {
                const { id, title } = field
                const change = draft.get(id)
                const current = change ? change.value : values.values[id]
                if (field.type === 'boolean') {
                  return (
                    <label className={styles.settingRow} key={id}>
                      {title}
                      <PluginSwitch label={title} checked={current === true} disabled={busy}
                        onChange={value => edit({ id, type: 'boolean', value })} />
                    </label>
                  )
                }
                if (field.type === 'text') {
                  return <TextInput key={id} label={title} disabled={busy} maxLength={4096} autoComplete="off"
                    value={typeof current === 'string' ? current : ''} onChange={value => edit({ id, type: 'text', value })} />
                }
                const bound = values.boundSecrets.includes(id)
                const clear = change?.value === null
                const setToken = (value: string | null) => edit({ id, type: 'secret', host: field.host, value })
                return (
                  <div key={id} className={styles.secret}>
                    <TextInput label={title} type="password" autoComplete="new-password" maxLength={2048}
                      disabled={busy || clear} value={typeof change?.value === 'string' ? change.value : ''}
                      placeholder={t(clear ? 'pages.plugins.unbind_pending' : bound ? 'pages.plugins.bound' : 'pages.plugins.token_unbound')}
                      onChange={setToken} />
                    <div className={styles.settingRow}>
                      <bdi className={styles.muted}>{field.host}</bdi>
                      {bound && (
                        <Button variant="ghost" size="sm" disabled={busy} onClick={() => setToken(clear ? '' : null)}>
                          {t(clear ? 'pages.plugins.undo_unbind' : 'pages.plugins.unbind')}
                        </Button>
                      )}
                    </div>
                  </div>
                )
              })}
            </section>
          )}
        </div>
      </Modal>
      <ConfirmDialog open={pending !== null} title={t('pages.plugins.activation_for', { name: plugin.name })}
        description={t(pending?.background ? 'pages.plugins.background_message' : 'pages.plugins.watch_warning')}
        confirmLabel={t(pending?.background ? 'pages.plugins.background_allow' : 'pages.plugins.watch_stop')}
        cancelLabel={t('pages.plugins.cancel')} busy={busy} onCancel={() => setPending(null)}
        onConfirm={() => {
          if (!pending) return
          setPending(null)
          actions.onActivation(plugin, pending.mode, pending.background)
        }}
      />
    </>
  )
}
