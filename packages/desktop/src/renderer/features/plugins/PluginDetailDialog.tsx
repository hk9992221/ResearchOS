import { lazy, Suspense } from 'react'
import { useQuery } from '@tanstack/react-query'
import { BookOpen, Check, Download, FlaskConical, NotebookPen, Puzzle, Sparkles, Zap } from 'lucide-react'

import { isPluginWritePermission, type MarketPluginDetail, type MarketPluginSummary, type PluginInfo } from '@researchos/shared'
import { Badge, Button, Modal, Skeleton } from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { queryKeys } from '../../lib/query'
import { shortDate, shortSha } from './marketFormat'
import styles from './Marketplace.module.css'

const Readme = lazy(() => import('./PluginReadme'))
const icons: Record<string, typeof Puzzle> = {
  literature: BookOpen, notes: NotebookPen, experiments: FlaskConical, ai: Sparkles, productivity: Zap
}

export function PluginIcon({ tag }: { tag?: string }) {
  const Icon = tag && Object.hasOwn(icons, tag) ? icons[tag]! : Puzzle
  return <span className={styles.icon} data-category={tag}><Icon size={22} aria-hidden /></span>
}

export function MarketAction({ plugin, busy, onInstall, onUpdate }: {
  plugin: MarketPluginSummary; busy: boolean; onInstall: () => void; onUpdate: () => void
}) {
  const t = useT()
  const installed = plugin.installedVersion !== null
  const done = installed && !plugin.updateAvailable
  return <Button className={styles.install} icon={done ? Check : Download} size="sm"
    disabled={busy || done} onClick={installed ? onUpdate : onInstall}>
    {t(done ? 'pages.plugins.action_installed' : installed ? 'pages.plugins.update' : 'pages.plugins.install')}
  </Button>
}

type Props = { onClose: () => void } & (
  { installed: PluginInfo; market?: never } |
  { market: MarketPluginSummary; installed?: never; busy: boolean; onInstall: (detail: MarketPluginDetail) => void; onUpdate: () => void }
)

export function PluginDetailDialog(props: Props) {
  const t = useT()
  const { installed, market } = props
  const plugin = installed ?? market
  const id = installed ? installed.id : market.pluginId
  const info = useQuery({
    queryKey: installed
      ? ['plugins', 'readme', id, installed.version, installed.updatedAt]
      : [...queryKeys.plugins.detail(id), market.registryId, market.latestVersion],
    queryFn: async () => {
      if (installed) {
        const data = await ipc.invoke('plugins.readme', { pluginId: id })
        return { ...data, detail: undefined }
      }
      const detail = await ipc.invoke('plugins.market.detail', { pluginId: id, registryId: market.registryId })
      return { readme: detail.readme, repo: detail.repo, remote: true, detail }
    },
    retry: false
  })
  const detail = info.data?.detail
  const repo = info.data?.repo ?? market?.repo
  const source = market?.registryName ?? (installed?.sourceType === 'registry'
    ? installed.registryId : t(installed?.sourceType === 'github' ? 'pages.plugins.source_github' : 'pages.plugins.source_local'))
  const contributions = installed?.contributions
  const entries = [
    ['sidebar', contributions?.sidebar],
    ['inspector', contributions?.inspector],
    ['commands', contributions?.commands],
    ['editor', contributions?.editor]
  ] as const
  return <Modal open width={780} onClose={props.onClose} closeLabel={t('pages.plugins.close')}
    title={<span className={styles.title}>
      <PluginIcon tag={market?.tags[0]} />
      <span className={styles.identity}>
        <span>{plugin.name}</span>
        <small>{market?.author ? market.author + ' · ' : ''}{id}</small>
      </span>
    </span>}
    headerActions={props.market && <MarketAction plugin={props.market} busy={props.busy || !detail}
      onInstall={() => { if (detail) props.onInstall(detail) }} onUpdate={props.onUpdate} />}
  >
    <div className={styles.content}>
      {plugin.description && <p>{plugin.description}</p>}
      <dl className={styles.facts}>
        <div><dt>{t('pages.plugins.col_version')}</dt><dd>v{installed ? installed.version : market.latestVersion}</dd></div>
        <div><dt>{t('pages.plugins.registry')}</dt><dd>{source}</dd></div>
        <div><dt>{t('pages.plugins.updated')}</dt><dd>{shortDate(plugin.updatedAt)}</dd></div>
        <div><dt>{t('pages.plugins.api_version')}</dt><dd>{installed ? installed.apiVersion : market.minApiVersion + '+'}</dd></div>
      </dl>
      <div className={styles.links}>
        {repo && <a href={'https://github.com/' + repo} target="_blank" rel="noreferrer">{repo} ↗</a>}
        {market?.verified && <Badge tone="success">{t('pages.plugins.verified')}</Badge>}
        {detail?.sha256 && <code title={detail.sha256}>SHA-256 · {shortSha(detail.sha256)}</code>}
      </div>
      <details className={styles.permissions}>
        <summary>{t('pages.plugins.permissions')} · {plugin.permissions.length}</summary>
        <div>
          {plugin.permissions.length === 0 && t('pages.plugins.no_permissions')}
          {plugin.permissions.map(permission => <Badge key={permission}
            tone={isPluginWritePermission(permission) || permission === 'network' ? 'warning' : 'neutral'}>
            {permission}
          </Badge>)}
        </div>
        {plugin.networkDomains.length > 0 && <p>{t('pages.plugins.network_domains')} · {plugin.networkDomains.join(', ')}</p>}
      </details>
      {info.isPending ? <Skeleton rows={6} /> : info.data?.readme?.trim() ?
        <Suspense fallback={<Skeleton rows={6} />}><Readme source={info.data.readme} repo={repo} /></Suspense> :
        <div className={styles.fallback}>
          <div className={styles.links}>
            {info.isError || info.data?.remote ? <>
              <span>{t('pages.plugins.readme_unavailable')}</span>
              <Button size="sm" onClick={() => void info.refetch()} loading={info.isFetching}>{t('pages.plugins.retry')}</Button>
            </> : t('pages.plugins.readme_empty')}
          </div>
          {entries.map(([key, items]) => items?.length ? <section key={key}>
            <h3>{t('pages.plugins.entries_' + key)}</h3>
            <ul>{items.map(item => <li key={item.id}>{item.title}</li>)}</ul>
          </section> : null)}
        </div>}
    </div>
  </Modal>
}
