import { useEffect, useRef, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'

import type {
  MarketPluginDetail,
  MarketPluginSummary,
  OpenPathResult,
  PluginInfo,
  PluginRegistryInfo,
  PluginPermission
} from '@researchos/shared'
import { isPluginWritePermission } from '@researchos/shared'

import {
  Banner,
  Button,
  ConfirmDialog,
  EmptyState,
  ErrorState,
  Page,
  PageHeader,
  Skeleton,
  Tabs
} from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { queryKeys } from '../../lib/query'
import { dismissToast, pushToast } from '../../state/toasts'
import { DiscoverView } from './DiscoverView'
import { GithubInstallDialog } from './GithubInstallDialog'
import { InstalledPluginsView } from './InstalledPluginsView'
import { PermissionDialog, type GrantTarget } from './PermissionDialog'
import { RegistrySettingsDialog } from './RegistrySettingsDialog'
import { localRefreshTime, requiresGrant } from './marketFormat'
import styles from './PluginManagerPage.module.css'

interface GrantState extends GrantTarget {
  readonly confirm: (permissions: PluginPermission[], networkDomains: string[]) => void
}

interface UpdateTarget {
  readonly pluginId: string
  readonly name: string
  readonly requiresApproval: boolean
  readonly registryId?: string
}

type TabId = 'installed' | 'discover'

/**
 * Plugin centre (route `/plugins`): installed lifecycle on one side, the cached
 * registry on the other. Every mutating action goes through the main process,
 * and any newly requested write/network scope is shown before it is granted.
 */
export function PluginManagerPage(): JSX.Element {
  const t = useT()
  const queryClient = useQueryClient()
  const [tab, setTab] = useState<TabId>('installed')
  const [busy, setBusy] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [grant, setGrant] = useState<GrantState | null>(null)
  const [uninstallTarget, setUninstallTarget] = useState<PluginInfo | null>(null)
  const [githubOpen, setGithubOpen] = useState(false)
  const [githubError, setGithubError] = useState<string | null>(null)
  const [sourcesOpen, setSourcesOpen] = useState(false)
  const refreshNotice = useRef<string | null>(null)
  const refreshing = useRef(false)

  // A warning stays in the global toast host until explicitly dismissed.
  const clearRefreshNotice = (): void => {
    if (refreshNotice.current !== null) dismissToast(refreshNotice.current)
    refreshNotice.current = null
  }

  useEffect(() => {
    const off = ipc.on('plugins.changed', event => {
      if (event.marketRefreshed) clearRefreshNotice()
    })
    return () => {
      off()
      refreshing.current = false
      clearRefreshNotice()
    }
  }, [])

  const list = useQuery({
    queryKey: queryKeys.plugins.list,
    queryFn: () => ipc.invoke('plugins.list')
  })

  const refreshQueries = async (): Promise<void> => {
    await queryClient.invalidateQueries({ queryKey: queryKeys.plugins.all })
  }

  const run = async (key: string, action: () => Promise<void>): Promise<boolean> => {
    setBusy(key)
    setError(null)
    try {
      await action()
      await refreshQueries()
      return true
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
      return false
    } finally {
      setBusy(null)
    }
  }

  const refreshMarket = async (): Promise<void> => {
    if (refreshing.current) return
    refreshing.current = true
    clearRefreshNotice()
    setBusy('market-refresh')
    setError(null)
    try {
      const { updatedRegistries, failedRegistries, totalPlugins, failure } =
        await ipc.invoke('plugins.market.refresh', { force: true })
      await refreshQueries()
      if (!refreshing.current) return
      if (failedRegistries > 0 || (updatedRegistries === 0 && failedRegistries === undefined)) {
        const title = updatedRegistries > 0
          ? t('pages.plugins.refresh_partial', { updated: updatedRegistries, failed: failedRegistries })
          : t('pages.plugins.market_offline')
        const message = failure === 'rateLimited' ? t('pages.plugins.refresh_limited')
          : failure === 'timeout' ? t('pages.plugins.refresh_timeout')
          : t('pages.plugins.refresh_check_source')
        refreshNotice.current = pushToast({ tone: 'warning', title, message })
      } else {
        const sources = queryClient.getQueryData<PluginRegistryInfo[]>(queryKeys.plugins.registries)
        const checked = sources?.length === 1 && sources[0]?.fetchedAt
        refreshNotice.current = pushToast({
          tone: 'success',
          title: t('pages.plugins.refresh_done', { total: totalPlugins }),
          message: checked ? localRefreshTime(checked) : undefined
        })
      }
    } catch {
      if (refreshing.current) {
        refreshNotice.current = pushToast({ tone: 'error', title: t('pages.plugins.refresh_error') })
      }
    } finally {
      refreshing.current = false
      setBusy(null)
    }
  }

  const toastInstalled = (key: 'install_done' | 'update_done', name: string): void => {
    pushToast({ tone: 'success', title: t(`pages.plugins.${key}`, { name }) })
  }

  const installLocal = async (mode: 'folder' | 'zip'): Promise<void> => {
    let picked: OpenPathResult
    try {
      picked =
        mode === 'folder'
          ? await ipc.invoke('app.pickFolder', { title: t('pages.plugins.pick_folder') })
          : await ipc.invoke('app.pickFile', {
              title: t('pages.plugins.pick_zip'),
              filters: [{ name: 'Zip', extensions: ['zip'] }]
            })
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
      return
    }
    const sourcePath = picked.canceled ? undefined : picked.paths[0]
    if (sourcePath === undefined) return
    await run('install', async () => {
      await ipc.invoke('plugins.install', { sourcePath })
    })
  }

  const enable = (plugin: PluginInfo): void => {
    if (plugin.permissions.every(scope => plugin.granted.includes(scope)) &&
        (!plugin.permissions.includes('network') || plugin.networkDomains.length > 0)) {
      void run(`enable:${plugin.id}`, async () => {
        await ipc.invoke('plugins.enable', { pluginId: plugin.id })
      })
      return
    }
    setGrant({
      name: plugin.name,
      permissions: plugin.permissions,
      networkDomains: plugin.networkDomains,
      confirm: (permissions, networkDomains) => {
        setGrant(null)
        void run(`enable:${plugin.id}`, async () => {
          await ipc.invoke('plugins.enable', {
            pluginId: plugin.id,
            permissions,
            networkDomains,
            confirmWriteScopes: permissions.some(isPluginWritePermission)
          })
        })
      }
    })
  }

  const fetchDetail = async (
    pluginId: string,
    registryId?: string
  ): Promise<MarketPluginDetail | null> => {
    setBusy(`detail:${pluginId}`)
    setError(null)
    try {
      return await ipc.invoke('plugins.market.detail', {
        pluginId,
        ...(registryId === undefined || registryId === '' ? {} : { registryId })
      })
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
      return null
    } finally {
      setBusy(null)
    }
  }

  const installMarket = async (
    plugin: MarketPluginSummary,
    detail?: MarketPluginDetail
  ): Promise<void> => {
    const resolved = detail ?? (await fetchDetail(plugin.pluginId, plugin.registryId))
    if (resolved === null) return
    if (!requiresGrant(resolved.permissions)) {
      await run(`install:${plugin.pluginId}`, async () => {
        await ipc.invoke('plugins.market.install', {
          pluginId: plugin.pluginId,
          registryId: plugin.registryId,
          permissions: resolved.permissions,
          networkDomains: resolved.networkDomains,
          confirmWriteScopes: false
        })
        toastInstalled('install_done', resolved.name)
      })
      return
    }
    setGrant({
      name: resolved.name,
      permissions: resolved.permissions,
      networkDomains: resolved.networkDomains,
      confirm: (permissions, networkDomains) => {
        setGrant(null)
        void run(`install:${plugin.pluginId}`, async () => {
          await ipc.invoke('plugins.market.install', {
            pluginId: plugin.pluginId,
            registryId: plugin.registryId,
            permissions,
            networkDomains,
            confirmWriteScopes: permissions.some(isPluginWritePermission)
          })
          toastInstalled('install_done', resolved.name)
        })
      }
    })
  }

  const updateMarket = async (target: UpdateTarget): Promise<void> => {
    if (!target.requiresApproval) {
      await run(`update:${target.pluginId}`, async () => {
        await ipc.invoke('plugins.market.update', { pluginId: target.pluginId })
        toastInstalled('update_done', target.name)
      })
      return
    }
    const resolved = await fetchDetail(target.pluginId, target.registryId)
    if (resolved === null) return
    // Every declared scope starts checked: the newly required ones are part of
    // the new manifest and the user must confirm the full grant set.
    setGrant({
      name: resolved.name,
      permissions: resolved.permissions,
      networkDomains: resolved.networkDomains,
      confirm: (permissions, networkDomains) => {
        setGrant(null)
        void run(`update:${target.pluginId}`, async () => {
          await ipc.invoke('plugins.market.update', {
            pluginId: target.pluginId,
            permissions,
            networkDomains,
            confirmWriteScopes: permissions.some(isPluginWritePermission)
          })
          toastInstalled('update_done', resolved.name)
        })
      }
    })
  }

  const updateInstalled = (plugin: PluginInfo): void => {
    if (plugin.sourceType === 'local') {
      void run('update:' + plugin.id, async () => {
        const file = await ipc.invoke('app.pickFile', {
          title: t('pages.plugins.pick_zip'),
          filters: [{ name: 'Zip', extensions: ['zip'] }]
        })
        if (file.canceled || !file.paths[0]) return
        await ipc.invoke('plugins.update', { pluginId: plugin.id, sourcePath: file.paths[0] })
        toastInstalled('update_done', plugin.name)
      })
      return
    }
    void updateMarket({
      pluginId: plugin.id,
      name: plugin.name,
      requiresApproval: plugin.updateRequiresApproval,
      registryId: plugin.registryId === '' ? undefined : plugin.registryId
    })
  }

  const checkUpdates = async (plugin: PluginInfo): Promise<void> => {
    await run('check-updates', async () => {
      const results = await ipc.invoke('plugins.market.checkUpdates', { pluginId: plugin.id })
      const updated = results.filter((result) => result.state === 'updated').length
      const pending = results.filter(
        (result) => result.state === 'pending-approval' || result.state === 'available'
      ).length
      const failed = results.filter((result) => result.state === 'failed').length
      pushToast({
        tone: failed > 0 ? 'warning' : 'success',
        title: t('pages.plugins.update_summary', { updated, pending, failed })
      })
    })
  }

  const installGithub = async (
    repo: string,
    tag: string,
    confirmUnverified: boolean
  ): Promise<void> => {
    setBusy('github-install')
    setGithubError(null)
    try {
      const info = await ipc.invoke('plugins.market.installFromGithub', {
        repo,
        ...(tag === '' ? {} : { tag }),
        confirmUnverified
      })
      setGithubOpen(false)
      setGithubError(null)
      await refreshQueries()
      // A release's manifest is known only after download. The install leaves
      // the plugin disabled; the same grant dialog then enables it.
      if (requiresGrant(info.permissions)) {
        setGrant({
          name: info.name,
          permissions: info.permissions,
          networkDomains: info.networkDomains,
          confirm: (permissions, networkDomains) => {
            setGrant(null)
            void run(`enable:${info.id}`, async () => {
              await ipc.invoke('plugins.enable', {
                pluginId: info.id,
                permissions,
                networkDomains,
                confirmWriteScopes: permissions.some(isPluginWritePermission)
              })
              toastInstalled('install_done', info.name)
            })
          }
        })
      } else {
        await ipc.invoke('plugins.enable', { pluginId: info.id, permissions: info.permissions })
        await refreshQueries()
        toastInstalled('install_done', info.name)
      }
    } catch (cause) {
      setGithubError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusy(null)
    }
  }

  if (list.isPending) {
    return (
      <Page>
        <PageHeader title={t('pages.plugins.title')} />
        <Skeleton rows={5} />
      </Page>
    )
  }

  if (list.isError) {
    return (
      <Page>
        <PageHeader title={t('pages.plugins.title')} />
        <ErrorState
          title={t('pages.plugins.load_failed')}
          message={list.error instanceof Error ? list.error.message : String(list.error)}
          onRetry={() => void list.refetch()}
          retryLabel={t('pages.plugins.retry')}
        />
      </Page>
    )
  }

  const plugins = list.data

  return (
    <Page>
      <PageHeader
        title={t('pages.plugins.title')}
        actions={
          <div className={styles.headerActions}>
            <Button
              variant="secondary"
              loading={busy === 'market-refresh'}
              onClick={() => void refreshMarket()}
              disabled={busy !== null || sourcesOpen}
            >
              {t('pages.plugins.refresh_now')}
            </Button>
            <Button variant="secondary" onClick={() => void installLocal('folder')} disabled={busy !== null}>
              {t('pages.plugins.install_folder')}
            </Button>
            <Button variant="secondary" onClick={() => void installLocal('zip')} disabled={busy !== null}>
              {t('pages.plugins.install_zip')}
            </Button>
            <Button
              variant="secondary"
              onClick={() => {
                setGithubError(null)
                setGithubOpen(true)
              }}
              disabled={busy !== null}
            >
              {t('pages.plugins.github_install')}
            </Button>
            <Button variant="secondary" onClick={() => setSourcesOpen(true)} disabled={busy !== null}>
              {t('pages.plugins.source_settings')}
            </Button>
          </div>
        }
      />

      {error !== null && (
        <Banner tone="danger" title={t('pages.plugins.action_failed')}>
          {error}
        </Banner>
      )}

      <Tabs
        label={t('pages.plugins.tab_label')}
        items={[
          { id: 'installed', label: t('pages.plugins.tab_installed') },
          { id: 'discover', label: t('pages.plugins.tab_discover') }
        ]}
        value={tab}
        onChange={(id) => setTab(id as TabId)}
      />

      {tab === 'installed' ? (
        plugins.length === 0 ? (
          <EmptyState title={t('pages.plugins.empty_title')} />
        ) : (
          <InstalledPluginsView
            plugins={plugins}
            busy={busy}
            onActivation={(plugin, mode, confirmBackground) =>
              void run(`activation:${plugin.id}`, async () => {
                await ipc.invoke('plugins.activation.set', { pluginId: plugin.id, mode, confirmBackground })
              })
            }
            onEnable={enable}
            onDisable={(plugin) =>
              void run(`disable:${plugin.id}`, async () => {
                await ipc.invoke('plugins.disable', { pluginId: plugin.id })
              })
            }
            onPermissions={plugin => setGrant({
              name: plugin.name,
              permissions: plugin.permissions,
              networkDomains: plugin.networkDomains,
              granted: plugin.granted,
              confirm: (permissions, networkDomains) => {
                setGrant(null)
                void run('grants:' + plugin.id, async () => {
                  await ipc.invoke('plugins.grants.set', {
                    pluginId: plugin.id,
                    permissions,
                    networkDomains,
                    confirmWriteScopes: permissions.some(isPluginWritePermission)
                  })
                })
              }
            })}
            onUninstall={setUninstallTarget}
            onUpdate={updateInstalled}
            onAutoUpdate={(plugin, enabled) =>
              void run(`auto-update:${plugin.id}`, async () => {
                await ipc.invoke('plugins.setAutoUpdate', { pluginId: plugin.id, enabled })
              })
            }
            error={error}
            onCheckUpdates={plugin => void checkUpdates(plugin)}
          />
        )
      ) : (
        <DiscoverView
          busy={busy}
          onInstall={(plugin, detail) => void installMarket(plugin, detail)}
          onUpdate={(plugin) =>
            void updateMarket({
              pluginId: plugin.pluginId,
              name: plugin.name,
              requiresApproval: plugin.requiresApproval,
              registryId: plugin.registryId
            })
          }
        />
      )}

      <PermissionDialog
        key={
          grant === null
            ? 'none'
            : `${grant.name}:${grant.permissions.join(',')}:${grant.networkDomains.join(',')}`
        }
        target={grant}
        busy={busy !== null}
        onCancel={() => setGrant(null)}
        onConfirm={(permissions, networkDomains) => grant?.confirm(permissions, networkDomains)}
      />

      <GithubInstallDialog
        open={githubOpen}
        busy={busy !== null}
        installError={githubError}
        onClose={() => {
          setGithubOpen(false)
          setGithubError(null)
        }}
        onInstall={(repo, tag, confirmUnverified) =>
          void installGithub(repo, tag, confirmUnverified)
        }
      />

      <RegistrySettingsDialog
        open={sourcesOpen}
        onClose={() => setSourcesOpen(false)}
        onRefresh={refreshMarket}
        refreshing={busy === 'market-refresh'}
      />

      <ConfirmDialog
        open={uninstallTarget !== null}
        tone="danger"
        title={t('pages.plugins.uninstall_title', { name: uninstallTarget?.name ?? '' })}
        description={t('pages.plugins.uninstall_description')}
        confirmLabel={t('pages.plugins.uninstall_confirm')}
        cancelLabel={t('pages.plugins.cancel')}
        busy={busy !== null}
        onCancel={() => setUninstallTarget(null)}
        onConfirm={() => {
          const target = uninstallTarget
          if (target === null) return
          setUninstallTarget(null)
          void run(`uninstall:${target.id}`, async () => {
            await ipc.invoke('plugins.uninstall', { pluginId: target.id })
          })
        }}
      />
    </Page>
  )
}