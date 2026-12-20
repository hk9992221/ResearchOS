import { useEffect, useState } from 'react'
import { useIsMutating, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { ArrowDownToLine, Check, RefreshCw } from 'lucide-react'

import type { ReleaseDownload } from '@researchos/shared'
import { Banner, Button, Card } from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { UpdateToken } from './UpdateToken'
import styles from './UpdatePanel.module.css'

const checkKey = ['app', 'update', 'check']
const downloadKey = ['app', 'update', 'download']

/** Checks run on demand. Opening Settings does not contact GitHub. */
export function UpdatePanel({ showToken = false }: { showToken?: boolean }): JSX.Element {
  const t = useT()
  const client = useQueryClient()
  const [savingToken, setSavingToken] = useState(false)
  const [percent, setPercent] = useState<number>()
  useEffect(() => ipc.on('app.update.progress', event => setPercent(event.percent)), [])
  const info = useQuery({
    queryKey: ['app', 'info'],
    queryFn: () => ipc.invoke('app.info')
  })
  const check = useQuery({
    queryKey: checkKey,
    queryFn: () => ipc.invoke('app.update.check'),
    retry: false,
    enabled: false
  })
  const download = useMutation({
    mutationKey: downloadKey,
    mutationFn: (name: string) => ipc.invoke('app.update.download', { name }),
    onMutate: () => setPercent(undefined),
    retry: false
  })
  const downloading = useIsMutating({ mutationKey: downloadKey }) > 0
  const result: ReleaseDownload | undefined = download.isError ? { status: 'failed' } : download.data
  const restarting = result?.status === 'installing'
  const busy = check.isFetching || downloading || restarting || savingToken
  const release = check.isFetching || check.isError ? undefined : check.data
  const windows = (info.data?.platform ?? ipc.platform) === 'win32'
  const assets = release?.assets.filter(asset => !windows || asset.name.endsWith('-setup.exe')) ?? []
  const status = check.isError ? 'failed'
    : release?.status === 'available' && !assets.length ? 'unsupported' : release?.status
  const available = status === 'available' && result?.status !== 'changed'
  const current = status === 'current' || status === 'unpublished'
  const message = (code: string) => !showToken && code === 'limited'
    ? t('pages.settings.update.welcomeLimited')
    : t('pages.settings.update.' + code)
  const Icon = current ? Check : available ? ArrowDownToLine : RefreshCw
  const progress = percent === undefined ? t('pages.settings.update.downloading')
    : percent === 100 ? t('pages.settings.update.verified')
    : t('pages.settings.update.progress', { percent })

  return (
    <Card>
      <div className={styles.panel}>
        <span className={styles.icon}><Icon size={20} aria-hidden /></span>
        <div className={styles.version} aria-live="polite">
          <strong>{available
            ? t('pages.settings.update.available', { version: release?.version ?? '' })
            : current ? t('pages.settings.update.current') : 'ResearchOS'}</strong>
          <span>{t('pages.settings.update.installed')} {info.data?.appVersion ?? '—'}</span>
        </div>
        {available ? assets.map(asset => (
          <Button
            key={asset.name}
            variant="primary"
            disabled={busy}
            loading={downloading && percent === undefined}
            onClick={() => download.mutate(asset.name)}
          >
            {restarting ? t('pages.settings.update.installing')
              : downloading && (windows || download.variables === asset.name) ? progress
              : windows ? t('pages.settings.update.install')
              : t('pages.settings.update.download') + ' · ' + asset.name.split('.').pop()?.toUpperCase()}
          </Button>
        )) : (
          <Button
            disabled={busy}
            loading={check.isFetching}
            onClick={() => {
              download.reset()
              void check.refetch()
            }}
          >
            {t(check.isFetching ? 'pages.settings.update.checking' : 'pages.settings.update.check')}
          </Button>
        )}
      </div>
      {downloading && percent !== undefined && (
        <progress className={styles.progress} value={percent} max={100} aria-label={progress} />
      )}
      {status && !current && status !== 'available' && (
        <Banner tone={status === 'unsupported' ? 'info' : 'danger'}>
          {message(status)}
        </Banner>
      )}
      {result && result.status !== 'canceled' && result.status !== 'installing' && (
        <Banner tone={result.status === 'saved' ? 'info' : 'danger'}>
          {result.status === 'saved'
            ? t('pages.settings.update.saved', { path: result.path })
            : message(result.status)}
        </Banner>
      )}
      {showToken && (
        <UpdateToken busy={busy} onSaving={setSavingToken} onChanged={() => {
          download.reset()
          if (status === 'limited' || status === 'unauthorized' || status === 'forbidden') {
            void client.resetQueries({ queryKey: checkKey, exact: true })
          }
        }} />
      )}
    </Card>
  )
}
