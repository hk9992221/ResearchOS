import { useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'

import type { AiRole, ProviderView, RoleView } from '@researchos/shared'

import {
  Badge,
  Banner,
  Button,
  Card,
  ConfirmDialog,
  ErrorState,
  SelectField,
  Skeleton,
  Table
} from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { queryKeys } from '../../lib/query'
import styles from './Settings.module.css'
import ai from './AiTab.module.css'
import { ProviderForm } from './ProviderForm'
import type { ProviderFormValues } from './provider-form'

interface LastAction {
  readonly tone: 'success' | 'warning' | 'danger'
  readonly text: string
}

const ROLE_LABEL: Record<AiRole, string> = {
  chat_main: 'pages.settings.ai.role.chat_main',
  embedding: 'pages.settings.ai.role.embedding',
  rerank: 'pages.settings.ai.role.rerank'
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

/** AI section: availability, providers, model cache, role assignments. */
export function AiTab(): JSX.Element {
  const t = useT()
  const queryClient = useQueryClient()

  const providersQuery = useQuery({
    queryKey: queryKeys.ai.providers,
    queryFn: () => ipc.invoke('ai.providers.list')
  })
  const rolesQuery = useQuery({
    queryKey: queryKeys.ai.roles,
    queryFn: () => ipc.invoke('ai.roles.list')
  })
  const availabilityQuery = useQuery({
    queryKey: queryKeys.ai.availability,
    queryFn: () => ipc.invoke('ai.availability', { refresh: false })
  })

  const [formOpen, setFormOpen] = useState(false)
  const [editing, setEditing] = useState<ProviderView | null>(null)
  const [saving, setSaving] = useState(false)
  const [formError, setFormError] = useState<unknown>(null)
  const [deleting, setDeleting] = useState<ProviderView | null>(null)
  const [lastAction, setLastAction] = useState<LastAction | null>(null)
  const [selectedProviderId, setSelectedProviderId] = useState<string>('')

  const providers = providersQuery.data ?? []
  const roles = rolesQuery.data ?? []
  const providerOptions = providers.map((provider) => ({
    value: provider.id,
    label: provider.name
  }))

  const effectiveProviderId =
    providers.some(provider => provider.id === selectedProviderId)
      ? selectedProviderId
      : (providers[0]?.id ?? '')

  const modelsQuery = useQuery({
    queryKey: queryKeys.ai.models(effectiveProviderId),
    queryFn: () => ipc.invoke('ai.models.list', { providerId: effectiveProviderId }),
    enabled: effectiveProviderId !== ''
  })

  const refreshRoles = async (): Promise<void> => {
    await queryClient.invalidateQueries({ queryKey: queryKeys.ai.roles })
    await queryClient.invalidateQueries({ queryKey: queryKeys.ai.availability })
  }

  const saveProvider = async (values: ProviderFormValues, enabled: boolean): Promise<void> => {
    setSaving(true)
    setFormError(null)
    try {
      if (editing === null) {
        await ipc.invoke('ai.providers.create', {
          provider: {
            name: values.name,
            protocol: values.protocol,
            baseUrl: values.baseUrl,
            apiKey: values.apiKey === '' ? undefined : values.apiKey,
            enabled
          }
        })
      } else {
        await ipc.invoke('ai.providers.update', {
          providerId: editing.id,
          patch: {
            name: values.name,
            protocol: values.protocol,
            baseUrl: values.baseUrl,
            apiKey: values.apiKey === '' ? undefined : values.apiKey,
            enabled
          }
        })
      }
      await queryClient.invalidateQueries({ queryKey: queryKeys.ai.all })
      setFormOpen(false)
      setEditing(null)
      setLastAction({ tone: 'success', text: t('pages.settings.ai.action_done') })
    } catch (cause) {
      setFormError(cause)
    } finally {
      setSaving(false)
    }
  }

  const testProvider = async (provider: ProviderView): Promise<void> => {
    setLastAction(null)
    try {
      const result = await ipc.invoke('ai.providers.test', { providerId: provider.id })
      setLastAction(
        result.ok
          ? {
              tone: 'success',
              text: t('pages.settings.ai.test_ok', {
                ms: result.latencyMs,
                n: result.modelCount
              })
            }
          : { tone: 'danger', text: result.error ?? t('pages.settings.ai.test_failed') }
      )
      await queryClient.invalidateQueries({ queryKey: queryKeys.ai.providers })
    } catch (cause) {
      setLastAction({ tone: 'danger', text: `${t('pages.settings.ai.test_failed')} ${errorText(cause)}` })
    }
  }

  const refreshModels = async (provider: ProviderView): Promise<void> => {
    setLastAction(null)
    try {
      const result = await ipc.invoke('ai.models.refresh', { providerId: provider.id })
      await queryClient.invalidateQueries({ queryKey: queryKeys.ai.all })
      setLastAction(
        result.total === 0
          ? {
              tone: 'warning',
              text: t('pages.settings.ai.sync_warning', { total: result.total })
            }
          : {
              tone: 'success',
              text: t('pages.settings.ai.sync_ok', {
                added: result.added,
                unavailable: result.markedUnavailable,
                total: result.total
              })
            }
      )
    } catch (cause) {
      setLastAction({ tone: 'danger', text: errorText(cause) })
    }
  }

  const deleteProvider = async (): Promise<void> => {
    if (deleting === null) return
    try {
      await ipc.invoke('ai.providers.delete', { providerId: deleting.id })
      await queryClient.invalidateQueries({ queryKey: queryKeys.ai.all })
      setDeleting(null)
      setLastAction({ tone: 'success', text: t('pages.settings.ai.action_done') })
    } catch (cause) {
      setDeleting(null)
      setLastAction({ tone: 'danger', text: errorText(cause) })
    }
  }

  if (providersQuery.isPending) return <Skeleton rows={5} />
  if (providersQuery.isError) {
    return (
      <ErrorState
        title={t('pages.settings.ai.unavailable_title')}
        message={providersQuery.error.message}
        retryLabel={t('shell.overview.error_retry')}
        onRetry={() => void providersQuery.refetch()}
      />
    )
  }

  const availability = availabilityQuery.data

  return (
    <>
      {lastAction !== null && <Banner tone={lastAction.tone}>{lastAction.text}</Banner>}
      <Card
        title={t('pages.settings.ai.card_providers')}
        actions={
          <Button
            variant="primary"
            size="sm"
            onClick={() => {
              setEditing(null)
              setFormError(null)
              setFormOpen(true)
            }}
          >
            {t('pages.settings.ai.btn_add_provider')}
          </Button>
        }
      >
        {providers.length === 0 && <p className={styles.secondary}>{t('pages.settings.ai.empty_providers')}</p>}
        {providers.map(provider => (
          <div className={ai.provider} key={provider.id}>
            <div className={ai.providerInfo}>
              <div className={styles.actions}>
                <strong>{provider.name}</strong>
                <Badge tone={provider.enabled ? 'success' : 'neutral'}>
                  {t(provider.enabled ? 'pages.settings.ai.enabled' : 'pages.settings.ai.disabled')}
                </Badge>
                <span className={styles.secondary}>
                  {t(provider.hasKey ? 'pages.settings.ai.key_saved' : 'pages.settings.ai.key_missing')}
                </span>
              </div>
              <span className={styles.secondary}>{t(`pages.settings.ai.protocol.${provider.protocol}`)}</span>
              <span className={ai.url}>{provider.baseUrl}</span>
            </div>
            <div className={styles.actions}>
              <Button size="sm" onClick={() => void testProvider(provider)}>
                {t('pages.settings.ai.btn_test')}
              </Button>
              <Button size="sm" onClick={() => {
                setSelectedProviderId(provider.id)
                void refreshModels(provider)
              }}>
                {t('pages.settings.ai.btn_sync')}
              </Button>
              <Button
                variant="ghost"
                size="sm"
                onClick={() => {
                  setEditing(provider)
                  setFormError(null)
                  setFormOpen(true)
                }}
              >
                {t('pages.settings.ai.btn_edit')}
              </Button>
              <Button variant="ghost" size="sm" onClick={() => setDeleting(provider)}>
                {t('pages.settings.ai.btn_delete')}
              </Button>
            </div>
          </div>
        ))}
      </Card>
      {providers.length > 0 && (
        <>
          <Card
            title={t('pages.settings.ai.card_roles')}
            actions={availability && (
              <Badge tone={availability.available ? 'success' : 'warning'}>
                {t(availability.available ? 'pages.settings.ai.ready_title' : 'pages.settings.ai.not_ready_title')}
              </Badge>
            )}
          >
            {availabilityQuery.isError && <Banner tone="warning">{availabilityQuery.error.message}</Banner>}
            {availability && !availability.available && (
              <p className={styles.secondary}>{t('pages.settings.ai.not_ready_message')}</p>
            )}
            {rolesQuery.isPending && <Skeleton rows={3} />}
            {rolesQuery.isError && <Banner tone="danger">{rolesQuery.error.message}</Banner>}
            {rolesQuery.data?.map(view => (
              <RoleAssignmentRow
                key={`${view.role}:${view.assignment?.providerId ?? ''}:${view.assignment?.modelId ?? ''}`}
                view={view}
                providers={providerOptions}
                onSaved={() => void refreshRoles()}
                onError={cause => setLastAction({ tone: 'danger', text: errorText(cause) })}
              />
            ))}
          </Card>
          <Card title={t('pages.settings.ai.card_models')} collapsible>
            <SelectField
              label={t('pages.settings.ai.field_provider')}
              value={effectiveProviderId}
              options={providerOptions}
              onChange={setSelectedProviderId}
            />
            {modelsQuery.isPending && <Skeleton rows={2} />}
            {modelsQuery.isError && <Banner tone="danger">{modelsQuery.error.message}</Banner>}
            {modelsQuery.data?.length === 0 && (
              <p className={styles.secondary}>{t('pages.settings.ai.empty_models')}</p>
            )}
            {modelsQuery.data !== undefined && modelsQuery.data.length > 0 && (
              <div className={styles.tableScroll}>
                <Table
                  label={t('pages.settings.ai.card_models')}
                  columns={[
                    t('pages.settings.ai.col_model_id'),
                    t('pages.settings.ai.col_model_name'),
                    t('pages.settings.ai.col_capability'),
                    t('pages.settings.ai.col_source'),
                    t('pages.settings.ai.col_available')
                  ]}
                >
                  {modelsQuery.data.map((model) => (
                    <tr key={model.modelId}>
                      <td>{model.modelId}</td>
                      <td>{model.displayName}</td>
                      <td>
                        {model.capabilities
                          .map((capability) => t(`pages.settings.ai.capability.${capability}`))
                          .join(', ')}
                      </td>
                      <td>
                        {model.source === 'manual'
                          ? t('pages.settings.ai.source_manual')
                          : t('pages.settings.ai.source_listed')}
                      </td>
                      <td>
                        {model.available
                          ? t('pages.settings.ai.available')
                          : t('pages.settings.ai.unavailable')}
                      </td>
                    </tr>
                  ))}
                </Table>
              </div>
            )}
          </Card>
        </>
      )}

      <ProviderForm
        key={editing?.id ?? 'new-provider'}
        open={formOpen}
        provider={editing}
        busy={saving}
        error={formError}
        onSubmit={(values, enabled) => void saveProvider(values, enabled)}
        onClose={() => {
          setFormOpen(false)
          setEditing(null)
        }}
      />

      <ConfirmDialog
        open={deleting !== null}
        title={t('pages.settings.ai.delete_provider_title')}
        description={
          deleting === null
            ? undefined
            : t('pages.settings.ai.delete_provider_message', { name: deleting.name })
        }
        confirmLabel={t('pages.settings.ai.btn_delete')}
        cancelLabel={t('common.cancel')}
        tone="danger"
        onConfirm={() => void deleteProvider()}
        onCancel={() => setDeleting(null)}
      />
    </>
  )
}

interface RoleAssignmentRowProps {
  readonly view: RoleView
  readonly providers: readonly { value: string; label: string }[]
  readonly onSaved: () => void
  readonly onError: (error: unknown) => void
}

function RoleAssignmentRow({ view, providers, onSaved, onError }: RoleAssignmentRowProps): JSX.Element {
  const t = useT()
  const [providerId, setProviderId] = useState(view.assignment?.providerId ?? '')
  const [modelId, setModelId] = useState(view.assignment?.modelId ?? '')
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  const modelsQuery = useQuery({
    queryKey: queryKeys.ai.models(providerId),
    queryFn: () => ipc.invoke('ai.models.list', { providerId }),
    enabled: providerId !== ''
  })

  const save = async (): Promise<void> => {
    setError(null)
    if (providerId === '') {
      setError(t('pages.settings.ai.error.role_provider'))
      return
    }
    if (modelId === '') {
      setError(t('pages.settings.ai.error.role_model'))
      return
    }
    setBusy(true)
    try {
      await ipc.invoke('ai.roles.set', { role: view.role, providerId, modelId })
      onSaved()
    } catch (cause) {
      onError(cause)
    } finally {
      setBusy(false)
    }
  }

  const clear = async (): Promise<void> => {
    setBusy(true)
    try {
      await ipc.invoke('ai.roles.clear', { role: view.role })
      setProviderId('')
      setModelId('')
      onSaved()
    } catch (cause) {
      onError(cause)
    } finally {
      setBusy(false)
    }
  }

  const unchanged = providerId === view.assignment?.providerId && modelId === view.assignment.modelId
  const current = view.assignment === null
    ? t('pages.settings.ai.role_unassigned')
    : t('pages.settings.ai.role_current', {
        target: `${view.providerName ?? ''} / ${view.assignment.modelId}`
      })

  return (
    <div className={ai.role}>
      <div className={ai.roleTitle}>
        <strong>{t(ROLE_LABEL[view.role])}</strong>
        <span className={styles.secondary}>{current}</span>
      </div>
      <div className={ai.controls}>
        <SelectField
          label={t('pages.settings.ai.role_provider_label', { role: t(ROLE_LABEL[view.role]) })}
          value={providerId}
          disabled={busy}
          options={[
            { value: '', label: t('pages.settings.ai.provider_placeholder') },
            ...providers
          ]}
          onChange={(value) => {
            setProviderId(value)
            setModelId('')
          }}
        />
        <SelectField
          label={t('pages.settings.ai.role_model_label', { role: t(ROLE_LABEL[view.role]) })}
          value={modelId}
          options={[
            { value: '', label: t('pages.settings.ai.model_placeholder') },
            ...(modelsQuery.data ?? []).map((model) => ({
              value: model.modelId,
              label: model.displayName
            }))
          ]}
          onChange={setModelId}
          disabled={busy || providerId === '' || modelsQuery.isPending || modelsQuery.isError}
        />
        <div className={styles.actions}>
          <Button
            size="sm" variant="primary" onClick={() => void save()}
            disabled={busy || !providerId || !modelId || unchanged}
          >
            {t('pages.settings.ai.btn_save_role')}
          </Button>
          <Button size="sm" variant="ghost" onClick={() => void clear()} disabled={busy || !view.assignment}>
            {t('pages.settings.ai.btn_clear_role')}
          </Button>
        </div>
      </div>
      {modelsQuery.isError && <Banner tone="danger">{modelsQuery.error.message}</Banner>}
      {error !== null && <Banner tone="danger">{error}</Banner>}
    </div>
  )
}
