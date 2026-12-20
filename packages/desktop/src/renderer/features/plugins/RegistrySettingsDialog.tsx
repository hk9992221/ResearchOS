import { useEffect, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'

import {
  AppError,
  AppErrorCode,
  isPluginMarketInterval,
  PLUGIN_MARKET_DEFAULT_INTERVAL,
  PLUGIN_MARKET_INTERVALS,
  PLUGIN_MARKET_MAX_INTERVAL_HOURS,
  type MarketSettings
} from '@researchos/shared'

import {
  Banner,
  Button,
  ErrorState,
  Mono,
  Modal,
  SelectField,
  Table,
  TextInput
} from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { queryKeys } from '../../lib/query'
import { pushToast } from '../../state/toasts'
import { localRefreshTime } from './marketFormat'
import styles from './PluginManagerPage.module.css'

const INTERVAL_KEYS: Readonly<Record<(typeof PLUGIN_MARKET_INTERVALS)[number], string>> = {
  off: 'pages.plugins.interval_off',
  '1h': 'pages.plugins.interval_1h',
  '6h': 'pages.plugins.interval_6h',
  '12h': 'pages.plugins.interval_12h',
  '24h': 'pages.plugins.interval_24h'
}

export interface RegistrySettingsDialogProps {
  readonly open: boolean
  readonly onClose: () => void
  readonly onRefresh: () => Promise<void>
  readonly refreshing: boolean
}

/** Plugin sources plus the market client settings, in one dialog. */
export function RegistrySettingsDialog({
  open,
  onClose,
  onRefresh,
  refreshing
}: RegistrySettingsDialogProps): JSX.Element {
  const t = useT()
  const queryClient = useQueryClient()
  const [name, setName] = useState('')
  const [url, setUrl] = useState('')
  const [addError, setAddError] = useState<string | null>(null)
  const [working, setWorking] = useState<string | null>(null)
  const [registryUrl, setRegistryUrl] = useState('')
  const [mirrorPrefix, setMirrorPrefix] = useState('')
  const [choice, setChoice] = useState<string>(PLUGIN_MARKET_DEFAULT_INTERVAL)
  const [hours, setHours] = useState('')
  const interval = choice === 'custom' ? hours + 'h' : choice
  const valid = isPluginMarketInterval(interval)
  const busy = working !== null || refreshing

  const registries = useQuery({
    queryKey: queryKeys.plugins.registries,
    queryFn: () => ipc.invoke('plugins.registries.list')
  })

  const settings = useQuery({
    queryKey: queryKeys.plugins.settings,
    queryFn: () => ipc.invoke('plugins.market.settings.get'),
    enabled: open
  })

  useEffect(() => {
    if (!open || settings.data === undefined) return
    setRegistryUrl(settings.data.registryUrl)
    setMirrorPrefix(settings.data.mirrorPrefix)
    const saved = settings.data.interval
    setChoice(PLUGIN_MARKET_INTERVALS.some(option => option === saved) ? saved : 'custom')
    setHours(saved === 'off' ? '' : saved.slice(0, -1))
  }, [open, settings.data])

  const addRegistry = async (): Promise<void> => {
    setWorking('add')
    setAddError(null)
    try {
      await ipc.invoke('plugins.registries.add', { name: name.trim(), url: url.trim() })
      setName('')
      setUrl('')
      await queryClient.invalidateQueries({ queryKey: queryKeys.plugins.all })
    } catch (cause) {
      const code = cause instanceof AppError ? cause.code : null
      setAddError(
        code === AppErrorCode.InvalidArgument
          ? t('pages.plugins.registry_add_invalid')
          : code === AppErrorCode.NotFound
            ? t('pages.plugins.registry_add_not_found')
            : t('pages.plugins.registry_add_failed')
      )
    } finally {
      setWorking(null)
    }
  }

  const removeRegistry = async (id: string): Promise<void> => {
    setWorking(`remove:${id}`)
    setAddError(null)
    try {
      await ipc.invoke('plugins.registries.remove', { id })
      await queryClient.invalidateQueries({ queryKey: queryKeys.plugins.all })
    } catch {
      setAddError(t('pages.plugins.registry_remove_failed'))
    } finally {
      setWorking(null)
    }
  }

  const saveSettings = async (): Promise<void> => {
    const current = settings.data
    if (!current || !valid || busy) return
    const patch: Partial<MarketSettings> = {}
    if (registryUrl.trim() !== current.registryUrl) patch.registryUrl = registryUrl.trim()
    if (mirrorPrefix.trim() !== current.mirrorPrefix) patch.mirrorPrefix = mirrorPrefix.trim()
    if (interval !== current.interval) patch.interval = interval
    setWorking('save')
    try {
      const next = await ipc.invoke('plugins.market.settings.update', patch)
      queryClient.setQueryData(queryKeys.plugins.settings, next)
      pushToast({ tone: 'success', title: t('pages.plugins.settings_saved') })
      if (patch.registryUrl !== undefined || patch.mirrorPrefix !== undefined) await onRefresh()
    } catch {
      pushToast({ tone: 'error', title: t('pages.plugins.action_failed') })
    } finally {
      setWorking(null)
    }
  }

  return (
    <Modal
      open={open}
      title={t('pages.plugins.source_settings')}
      onClose={onClose}
      width={760}
      footer={
        <>
          <Button variant="secondary" onClick={() => void onRefresh()} loading={refreshing} disabled={busy}>
            {t('pages.plugins.refresh_now')}
          </Button>
          <Button variant="secondary" onClick={onClose} disabled={working !== null}>
            {t('pages.plugins.close')}
          </Button>
        </>
      }
    >
      {registries.isError ? (
        <ErrorState
          title={t('pages.plugins.load_failed')}
          message={
            registries.error instanceof Error ? registries.error.message : String(registries.error)
          }
          onRetry={() => void registries.refetch()}
          retryLabel={t('pages.plugins.retry')}
        />
      ) : (
        <Table
          label={t('pages.plugins.source_settings')}
          columns={[
            t('pages.plugins.sources_name'),
            t('pages.plugins.sources_url'),
            t('pages.plugins.sources_plugins'),
            t('pages.plugins.sources_fetched'),
            t('pages.plugins.col_actions')
          ]}
        >
          {(registries.data ?? []).map((registry) => (
            <tr key={registry.id}>
              <td>{registry.name}</td>
              <td className={styles.sourceUrl}>
                <Mono>{registry.url}</Mono>
              </td>
              <td>{registry.pluginCount}</td>
              <td className={styles.fetchedAt}>
                <time dateTime={registry.fetchedAt ?? undefined}>{localRefreshTime(registry.fetchedAt)}</time>
              </td>
              <td>
                {!registry.official && (
                  <Button
                    variant="danger"
                    size="sm"
                    loading={working === `remove:${registry.id}`}
                    disabled={busy}
                    onClick={() => void removeRegistry(registry.id)}
                  >
                    {t('pages.plugins.sources_remove')}
                  </Button>
                )}
              </td>
            </tr>
          ))}
        </Table>
      )}

      <div className={styles.addRow}>
        <div className={styles.nameField}>
          <TextInput
            label={t('pages.plugins.sources_name')}
            value={name}
            onChange={setName}
          />
        </div>
        <div className={styles.searchField}>
          <TextInput label={t('pages.plugins.sources_url')} value={url} onChange={setUrl} />
        </div>
        <Button
          variant="secondary"
          loading={working === 'add'}
          disabled={busy || name.trim() === '' || url.trim() === ''}
          onClick={() => void addRegistry()}
        >
          {t('pages.plugins.sources_add')}
        </Button>
      </div>
      {addError !== null && (
        <Banner tone="danger" title={addError} />
      )}

      <div className={styles.settingsForm}>
        <TextInput
          label={t('pages.plugins.market_registry_url')}
          value={registryUrl}
          onChange={setRegistryUrl}
          placeholder="https://"
        />
        <TextInput
          label={t('pages.plugins.market_mirror_prefix')}
          value={mirrorPrefix}
          onChange={setMirrorPrefix}
          placeholder="https://"
        />
        <div className={styles.intervalRow}>
          <SelectField
            label={t('pages.plugins.market_interval')}
            value={choice}
            options={[
              ...PLUGIN_MARKET_INTERVALS.map(value => ({ value, label: t(INTERVAL_KEYS[value]) })),
              { value: 'custom', label: t('pages.plugins.interval_custom') }
            ]}
            onChange={setChoice}
          />
          {choice === 'custom' && (
            <TextInput
              type="number"
              inputMode="numeric"
              label={t('pages.plugins.interval_hours')}
              min={1}
              max={PLUGIN_MARKET_MAX_INTERVAL_HOURS}
              step={1}
              value={hours}
              onChange={setHours}
              error={valid ? undefined : t('pages.plugins.interval_invalid', {
                max: PLUGIN_MARKET_MAX_INTERVAL_HOURS
              })}
            />
          )}
          <Button
            variant="primary"
            loading={working === 'save'}
            disabled={busy || !valid || settings.isPending || settings.isError}
            onClick={() => void saveSettings()}
          >
            {t('pages.plugins.settings_save')}
          </Button>
        </div>
      </div>
    </Modal>
  )
}