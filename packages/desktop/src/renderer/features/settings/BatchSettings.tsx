import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import type { CommandMap, ProviderView } from '@researchos/shared'
import { Badge, Banner, Button, Card, ConfirmDialog, SelectField } from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { queryKeys } from '../../lib/query'
import ai from './AiTab.module.css'
import styles from './Settings.module.css'

type BatchJob = CommandMap['ai.batch.status']['res']['jobs'][number]

export function BatchSettings({ providers }: { providers: ProviderView[] }): JSX.Element {
  const t = useT()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [target, setTarget] = useState<BatchJob | null>(null)
  const status = useQuery({
    queryKey: [...queryKeys.ai.all, 'batch'],
    queryFn: () => ipc.invoke('ai.batch.status'),
    refetchInterval: 5000
  })
  const execute = async (action: () => Promise<unknown>): Promise<void> => {
    setBusy(true)
    setError('')
    try {
      await action()
      await status.refetch()
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusy(false)
      setTarget(null)
    }
  }
  const cancelling = target?.state === 'running'
  return (
    <Card title={t('pages.settings.ai.batch.title')}>
      {providers.map(provider => (
        <SelectField
          key={provider.id}
          label={provider.name}
          disabled={busy || !status.data || status.isError}
          value={status.data?.search.includes(provider.id) ? 'all' : status.data?.enabled.includes(provider.id) ? 'batch' : 'instant'}
          options={[
            { value: 'instant', label: t('pages.settings.ai.batch.instant') },
            { value: 'batch', label: t('pages.settings.ai.batch.auto') },
            { value: 'all', label: t('pages.settings.ai.batch.all') }
          ]}
          onChange={mode => void execute(() => ipc.invoke('ai.batch.set', {
            providerId: provider.id,
            enabled: mode !== 'instant',
            includeSearch: mode === 'all'
          }))}
        />
      ))}
      <p className={styles.secondary}>{t('pages.settings.ai.batch.hint')}</p>
      {(error || status.isError) && <Banner tone="danger">{error || status.error?.message}</Banner>}
      {status.data?.jobs.map(job => (
        <div className={ai.provider} key={job.id}>
          <div className={ai.providerInfo}>
            <div className={ai.roleTitle}>
              <strong>{job.model}</strong>
              <Badge tone={job.error ? 'warning' : job.state === 'ready' ? 'success' : 'neutral'}>
                {t('pages.settings.ai.batch.' + job.state)}
              </Badge>
              {t('pages.settings.ai.batch.count', { n: job.count })}
            </div>
            <span className={ai.url}>{job.remoteId ?? job.id} · {new Date(job.createdAt).toLocaleString()}</span>
            {job.error && <span className={styles.secondary}>{job.error}</span>}
          </div>
          <Button
            size="sm"
            variant="ghost"
            disabled={busy || (job.state === 'submitting' && Date.now() - Date.parse(job.createdAt) < 300000)}
            onClick={() => setTarget(job)}
          >
            {t(job.state === 'running' ? 'pages.settings.ai.batch.stop' : 'pages.settings.ai.batch.clear')}
          </Button>
        </div>
      ))}
      <ConfirmDialog
        open={target !== null}
        title={t(cancelling ? 'pages.settings.ai.batch.stop' : 'pages.settings.ai.batch.clear')}
        description={t(cancelling ? 'pages.settings.ai.batch.stopHint' : 'pages.settings.ai.batch.clearHint')}
        confirmLabel={t(cancelling ? 'pages.settings.ai.batch.stop' : 'pages.settings.ai.batch.clear')}
        cancelLabel={t('common.cancel')}
        tone="danger"
        onConfirm={() => { if (target && !busy) void execute(() => ipc.invoke('ai.batch.dismiss', { id: target.id })) }}
        onCancel={() => setTarget(null)}
      />
    </Card>
  )
}
