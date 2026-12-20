import { useMemo, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { ChevronRight, Search, ShieldCheck } from 'lucide-react'

import { PLUGIN_MARKET_TAG_LABELS, type MarketPluginDetail, type MarketPluginSummary } from '@researchos/shared'
import { Banner, EmptyState, ErrorState, Skeleton, SwitchField } from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { queryKeys } from '../../lib/query'
import { MarketAction, PluginDetailDialog, PluginIcon } from './PluginDetailDialog'
import styles from './Marketplace.module.css'

export interface DiscoverViewProps {
  readonly busy: string | null
  readonly refreshFailed: boolean
  readonly onInstall: (plugin: MarketPluginSummary, detail?: MarketPluginDetail) => void
  readonly onUpdate: (plugin: MarketPluginSummary) => void
}

const categories = [...PLUGIN_MARKET_TAG_LABELS, 'other']
const groupOf = (plugin: MarketPluginSummary) =>
  plugin.tags.find(tag => categories.includes(tag)) ?? 'other'
const keyOf = (plugin: MarketPluginSummary) => plugin.registryId + ':' + plugin.pluginId

export function DiscoverView({ busy, refreshFailed, onInstall, onUpdate }: DiscoverViewProps): JSX.Element {
  const t = useT()
  const [search, setSearch] = useState('')
  const [category, setCategory] = useState('all')
  const [verified, setVerified] = useState(false)
  const [source, setSource] = useState('')
  const [order, setOrder] = useState('recent')
  const [selected, setSelected] = useState('')
  const market = useQuery({
    queryKey: queryKeys.plugins.market(),
    queryFn: () => ipc.invoke('plugins.market.search', {})
  })
  const catalog = market.data ?? []
  const selectedPlugin = catalog.find(plugin => keyOf(plugin) === selected)
  const sources = new Map(catalog.map(plugin => [plugin.registryId, plugin.registryName]))
  const filtered = useMemo(() => {
    const terms = search.toLowerCase().trim().split(/\s+/)
    return catalog.filter(plugin => {
      if ((source && source !== plugin.registryId) || (verified && !plugin.verified)) return false
      const haystack = [plugin.name, plugin.pluginId, plugin.author, plugin.description, ...plugin.tags].join(' ').toLowerCase()
      return terms.every(term => haystack.includes(term))
    }).sort((a, b) => {
      if (order === 'recent') {
        const delta = (Date.parse(b.updatedAt ?? '') || 0) - (Date.parse(a.updatedAt ?? '') || 0)
        if (delta) return delta
      }
      return a.name.localeCompare(b.name)
    })
  }, [catalog, source, verified, search, order])
  const matching = (tag: string) => tag === 'all' ? filtered :
    filtered.filter(plugin => tag === 'other' ? groupOf(plugin) === tag : plugin.tags.includes(tag))
  const groups = category === 'all'
    ? categories.map(tag => ({ tag, items: filtered.filter(plugin => groupOf(plugin) === tag) }))
    : [{ tag: category, items: matching(category) }]
  const label = (tag: string) => t('pages.plugins.tag_' + tag)

  return <div className={styles.market}>
    {refreshFailed && <Banner tone="warning" title={t('pages.plugins.market_offline')} />}
    <div className={styles.toolbar}>
      <label className={styles.search}>
        <Search size={16} aria-hidden />
        <input type="search" aria-label={t('pages.plugins.market_search')} placeholder={t('pages.plugins.market_search')}
          value={search} onChange={event => setSearch(event.target.value)} />
      </label>
      <SwitchField label={t('pages.plugins.verified_only')} checked={verified} onChange={setVerified} />
      <label className={styles.filter}>{t('pages.plugins.registry')}
        <select value={source} onChange={event => setSource(event.target.value)}>
          <option value="">{label('all')}</option>
          {Array.from(sources, ([id, name]) => <option key={id} value={id}>{name}</option>)}
        </select>
      </label>
      <label className={styles.filter}>{t('pages.plugins.sort')}
        <select value={order} onChange={event => setOrder(event.target.value)}>
          <option value="recent">{t('pages.plugins.recent')}</option>
          <option value="name">{t('pages.plugins.by_name')}</option>
        </select>
      </label>
    </div>
    <div role="group" aria-label={t('pages.plugins.tags')} className={styles.tabs}>
      {['all', ...categories].map(tag => {
        const count = matching(tag).length
        if (tag === 'other' && !count && category !== tag) return null
        return <button key={tag} type="button" aria-pressed={category === tag} onClick={() => setCategory(tag)}>
          {label(tag)} <span>{count}</span>
        </button>
      })}
    </div>
    {market.isPending ? <Skeleton rows={5} /> : market.isError ?
      <ErrorState title={t('pages.plugins.load_failed')} message={market.error.message}
        onRetry={() => void market.refetch()} retryLabel={t('pages.plugins.retry')} /> :
      !groups.some(group => group.items.length) ? <EmptyState title={t('pages.plugins.discover_empty')} /> :
      groups.map(({ tag, items }) => {
        if (!items.length) return null
        const preview = category === 'all' && !search.trim() && items.length > 4
        return <section key={tag}>
          <div className={styles.groupHead}>
            <h2>{label(tag)} <span>{items.length}</span></h2>
            {preview && <button type="button" onClick={() => setCategory(tag)}>
              {t('pages.plugins.view_all')} <ChevronRight size={15} aria-hidden />
            </button>}
          </div>
          <div className={styles.grid}>
            {(preview ? items.slice(0, 4) : items).map(plugin => (
              <article key={keyOf(plugin)} className={styles.card}>
                <div className={styles.head}>
                  <PluginIcon tag={groupOf(plugin)} />
                  <div className={styles.identity}>
                    <button type="button" className={styles.name} title={plugin.name}
                      aria-haspopup="dialog" onClick={() => setSelected(keyOf(plugin))}>{plugin.name}</button>
                    <div className={plugin.verified ? styles.verified : styles.author}>
                      {plugin.verified && <ShieldCheck size={14} aria-label={t('pages.plugins.verified')} />}
                      <span>{plugin.author || plugin.registryName}</span>
                    </div>
                  </div>
                  <MarketAction plugin={plugin} busy={busy !== null} onInstall={() => onInstall(plugin)}
                    onUpdate={() => onUpdate(plugin)} />
                </div>
                <div className={styles.identifier}>{plugin.pluginId}</div>
                <p>{plugin.description}</p>
                <div className={styles.foot}>
                  <span>{plugin.registryName}</span>
                  {plugin.updatedAt && <time dateTime={plugin.updatedAt}>{plugin.updatedAt.slice(0, 10)}</time>}
                  <bdi>v{plugin.latestVersion}</bdi>
                </div>
              </article>
            ))}
          </div>
        </section>
      })}
    {selectedPlugin && <PluginDetailDialog key={selected} market={selectedPlugin}
      busy={busy !== null} onClose={() => setSelected('')}
      onInstall={detail => { setSelected(''); onInstall(selectedPlugin, detail) }}
      onUpdate={() => { setSelected(''); onUpdate(selectedPlugin) }} />}
  </div>
}
