import { useState } from 'react'
import { useIsMutating, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type { SubscriptionDisposition, SubscriptionResult } from '@researchos/shared'
import { Badge, Banner, Button, SelectField, Skeleton, TextInput } from '../../design/components'
import { useT } from '../../i18n'
import type { ToolProps } from './LibraryTools'
import { literatureApi } from './api'
import styles from './libraryTools.module.css'

export const subscriptionResultKey = (projectId: string) => ['literature', projectId, 'subscriptionResults']

export function orderSubscriptionResults(results: readonly SubscriptionResult[], sort: string, text: string): SubscriptionResult[] {
  const words = text.trim().toLowerCase().split(/\s+/u).filter(Boolean)
  const count = (value: string) => words.filter(word => value.toLowerCase().includes(word)).length
  const date = (result: SubscriptionResult) => result.entry.publishedDate ?? String(result.entry.year ?? '')
  const found = (result: SubscriptionResult) => !words.length ||
    count(result.entry.title) > 0 || count(result.entry.abstract ?? '') > 0
  return results.filter(found).sort((left, right) => {
    if (sort === 'relevance') {
      const title = count(right.entry.title) - count(left.entry.title)
      if (title) return title
      const abstract = count(right.entry.abstract ?? '') - count(left.entry.abstract ?? '')
      if (abstract) return abstract
    }
    return date(right).localeCompare(date(left)) || left.id.localeCompare(right.id)
  })
}

export function SubscriptionResults(props: ToolProps) {
  const { projectId, folderId, writeKey, onChanged } = props
  const t = useT()
  const client = useQueryClient()
  const key = subscriptionResultKey(projectId)
  const query = useQuery({ queryKey: key, queryFn: () => literatureApi.subscriptionResults(projectId), networkMode: 'always' })
  const [filter, setFilter] = useState('pending')
  const [sort, setSort] = useState('date')
  const [text, setText] = useState('')
  const [page, setPage] = useState(0)
  const busy = useIsMutating({ mutationKey: writeKey }) > 0
  const mutation = useMutation({
    networkMode: 'always', mutationKey: writeKey,
    mutationFn: async (action: { resultId: string; read?: boolean; disposition?: SubscriptionDisposition } |
      { import: SubscriptionResult } | { seen: number }) => {
      if ('import' in action) {
        await literatureApi.importEntries(projectId, [action.import.entry], folderId)
        onChanged()
      } else if ('seen' in action) await literatureApi.subscriptionSeen(projectId, action.seen)
      else await literatureApi.subscriptionState({ projectId, ...action })
    },
    onSettled: () => { void client.invalidateQueries({ queryKey: key }) }
  })
  if (query.isPending) return <Skeleton rows={3} />
  if (query.isError) return <Banner tone="danger" action={<Button size="sm" onClick={() => void query.refetch()}>
    {t('pages.literature.btn_retry')}</Button>}>{query.error.message}</Banner>
  const rows = query.data ?? []
  const visible = orderSubscriptionResults(rows.filter(row => (
    filter === 'all' || filter === 'new' && row.isNew || filter === 'unread' && !row.read ||
    filter === 'imported' && row.imported || filter === row.disposition && (filter !== 'pending' || !row.imported)
  )), sort, text)
  const size = 50
  const at = Math.min(page, Math.max(0, Math.ceil(visible.length / size) - 1))
  const maxBatch = rows.reduce((maximum, row) => Math.max(maximum, row.batch), 0)
  return <>
    <div className={styles.bar}>
      <SelectField label={t('review.subscription_filter')} value={filter} options={
        ['pending', 'later', 'ignored', 'unread', 'new', 'imported', 'all'].map(value => ({ value, label: t('review.subscription_' + value) }))
      } onChange={value => { setFilter(value); setPage(0) }} />
      <SelectField label={t('review.subscription_sort')} value={sort} options={
        ['date', 'relevance'].map(value => ({ value, label: t('review.subscription_' + value) }))
      } onChange={value => { setSort(value); setPage(0) }} />
      <TextInput type="search" label={t('review.subscription_keyword')} value={text} onChange={value => { setText(value); setPage(0) }} />
      <Button size="sm" disabled={busy || !rows.some(row => row.isNew)}
        onClick={() => mutation.mutate({ seen: maxBatch })}>{t('review.subscription_seen')}</Button>
    </div>
    {mutation.error && <Banner tone="danger">{mutation.error.message}</Banner>}
    {!visible.length && <p className={styles.empty}>{t('libraryTools.noResults')}</p>}
    <div className={styles.list}>
      {visible.slice(at * size, (at + 1) * size).map(row => <div className={styles.row} key={row.id}>
        <div className={styles.grow}>
          <span className={styles.title}>{row.entry.title}</span>
          <span className={styles.hint}>{[row.entry.authors.join(', '), row.entry.publishedDate ?? row.entry.year, row.entry.doi].filter(Boolean).join(' · ')}</span>
          <span className={styles.hint}>{row.sources.map(source => source.value).join(' · ')}</span>
          <div className={styles.inline}>
            {row.isNew && <Badge tone="info">{t('review.subscription_new')}</Badge>}
            {row.imported && <Badge tone="success">{t('review.subscription_imported')}</Badge>}
            {row.weak && <Badge tone="warning">{t('review.subscription_candidate')}</Badge>}
          </div>
        </div>
        <Button size="sm" disabled={busy} onClick={() => mutation.mutate({ resultId: row.id, read: !row.read })}>
          {t(row.read ? 'review.subscription_unread' : 'review.subscription_read')}
        </Button>
        <SelectField label={t('review.subscription_disposition')} value={row.disposition}
          disabled={busy} options={['pending', 'later', 'ignored'].map(value => ({ value, label: t('review.subscription_' + value) }))}
          onChange={value => mutation.mutate({ resultId: row.id, disposition: value as SubscriptionDisposition })} />
        <Button variant="primary" size="sm" disabled={busy || row.imported}
          onClick={() => mutation.mutate({ import: row })}>{t('review.subscription_import')}</Button>
      </div>)}
    </div>
    {visible.length > size && <div className={styles.bar}>
      <Button size="sm" disabled={!at} onClick={() => setPage(at - 1)}>{t('pages.literature.btn_prev')}</Button>
      <span>{at + 1} / {Math.ceil(visible.length / size)}</span>
      <Button size="sm" disabled={(at + 1) * size >= visible.length} onClick={() => setPage(at + 1)}>{t('pages.literature.btn_next')}</Button>
    </div>}
  </>
}
