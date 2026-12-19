import { useIsMutating, useMutation, useQuery } from '@tanstack/react-query'

import type { ReleaseDownload } from '@researchos/shared'
import { Banner, Button, Card, Row, Rows } from '../../design/components'
import { useT } from '../../i18n'
import { formatBytes } from '../../lib/bytes'
import { ipc } from '../../lib/ipc'

const downloadKey = ['app', 'update', 'download']

/** Checks run on demand. Opening Settings does not contact GitHub. */
export function UpdatePanel(): JSX.Element {
  const t = useT()
  const info = useQuery({
    queryKey: ['app', 'info'],
    queryFn: () => ipc.invoke('app.info')
  })
  const check = useQuery({
    queryKey: ['app', 'update', 'check'],
    queryFn: () => ipc.invoke('app.update.check'),
    retry: false,
    enabled: false
  })
  const download = useMutation({
    mutationKey: downloadKey,
    mutationFn: (name: string) => ipc.invoke('app.update.download', { name }),
    retry: false
  })
  const downloading = useIsMutating({ mutationKey: downloadKey }) > 0
  const busy = check.isFetching || downloading
  const release = check.isFetching || check.isError ? undefined : check.data
  const result: ReleaseDownload | undefined = download.isError ? { status: 'failed' } : download.data
  const status = check.isError ? 'failed' : release?.status

  return (
    <Card
      title="ResearchOS"
      actions={
        <Button
          disabled={busy}
          onClick={() => {
            download.reset()
            void check.refetch()
          }}
        >
          {t(check.isFetching ? 'pages.settings.update.checking' : 'pages.settings.update.check')}
        </Button>
      }
    >
      <Rows>
        <Row label={t('pages.settings.update.installed')} value={info.data?.appVersion ?? '—'} mono />
        {release?.version && (
          <Row label={t('pages.settings.update.latest')} value={release.version} mono />
        )}
        {release?.assets.map(asset => (
          <Row
            key={asset.name}
            label={asset.name + ' · ' + formatBytes(asset.size, t)}
            value={
              <Button variant="primary" disabled={busy} onClick={() => download.mutate(asset.name)}>
                {t(download.isPending && download.variables === asset.name
                  ? 'pages.settings.update.downloading'
                  : 'pages.settings.update.download')}
              </Button>
            }
          />
        ))}
      </Rows>
      {status && status !== 'available' && (
        <Banner tone={status === 'failed' || status === 'limited' ? 'danger' : 'info'}>
          {t('pages.settings.update.' + status)}
        </Banner>
      )}
      {result && result.status !== 'canceled' && (
        <Banner tone={result.status === 'saved' ? 'info' : 'danger'}>
          {result.status === 'saved'
            ? t('pages.settings.update.saved', { path: result.path })
            : t('pages.settings.update.' + result.status)}
        </Banner>
      )}
    </Card>
  )
}
