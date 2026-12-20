import { useEffect, useMemo, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Regex } from 'lucide-react'

import type { ModelInfo } from '@researchos/shared'
import {
  Banner,
  Button,
  Card,
  SelectField,
  Skeleton,
  Table,
  TextInput,
  type SelectOption
} from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { queryKeys } from '../../lib/query'
import {
  searchModels,
  type MatchRange,
  type ModelSearchRequest,
  type ModelSearchResult
} from './model-search'
import styles from './ModelCache.module.css'

const SEARCH_DELAY = 120
const REGEX_TIMEOUT = 1500
const EMPTY: ModelInfo[] = []

// Only literal searches execute in the renderer. A regex that backtracks for too
// long can be stopped by terminating the worker, even while RegExp.exec is busy.
function useMatches(models: ModelInfo[], query: string, regex: boolean): ModelSearchResult | null {
  const request = useMemo<ModelSearchRequest>(() => ({ models, query, regex }), [models, query, regex])
  const [reply, setReply] = useState<{ request: ModelSearchRequest; result: ModelSearchResult }>()
  useEffect(() => {
    if (!query || !regex || !models.length) return
    let active = true
    let worker: Worker | undefined
    let timeout: number | undefined
    const finish = (result: ModelSearchResult) => {
      if (!active) return
      active = false
      window.clearTimeout(timeout)
      worker?.terminate()
      setReply({ request, result })
    }
    const delay = window.setTimeout(() => {
      try {
        worker = new Worker(new URL('./model-search.worker.ts', import.meta.url), { type: 'module' })
        worker.onmessage = (event: MessageEvent<ModelSearchResult>) => finish(event.data)
        worker.onerror = () => finish({ error: 'failed' })
        timeout = window.setTimeout(() => finish({ error: 'timeout' }), REGEX_TIMEOUT)
        worker.postMessage({
          query,
          regex,
          models: models.map(({ modelId, displayName }) => ({ modelId, displayName }))
        })
      } catch {
        finish({ error: 'failed' })
      }
    }, SEARCH_DELAY)
    return () => {
      active = false
      window.clearTimeout(delay)
      window.clearTimeout(timeout)
      worker?.terminate()
    }
  }, [request, query, regex, models])

  return useMemo(() => {
    if (!query || !models.length) return { matches: models.map((_, index) => ({ index, id: [], name: [] })) }
    if (!regex) return searchModels(request)
    return reply?.request === request ? reply.result : null
  }, [models, query, regex, request, reply])
}

function highlight(text: string, hits: MatchRange[]) {
  if (!hits.length) return text
  const parts: Array<string | JSX.Element> = []
  let offset = 0
  for (const [start, end] of hits) {
    parts.push(
      text.slice(offset, start),
      <mark key={start} className={styles.hit}>
        {text.slice(start, end)}
      </mark>
    )
    offset = end
  }
  parts.push(text.slice(offset))
  return parts
}

export function ModelCache({ providers, selected, onSelect }: {
  providers: readonly SelectOption[]
  selected: string
  onSelect: (id: string) => void
}): JSX.Element {
  const t = useT()
  const [query, setQuery] = useState('')
  const [regex, setRegex] = useState(true)
  const providerId = providers.find((item) => item.value === selected)?.value ?? providers[0]?.value ?? ''
  const modelsQuery = useQuery({
    queryKey: queryKeys.ai.models(providerId),
    queryFn: () => ipc.invoke('ai.models.list', { providerId }),
    enabled: !!providerId
  })
  const models = modelsQuery.data ?? EMPTY
  const result = useMatches(models, query, regex)
  const matches = result && 'matches' in result ? result.matches : null
  const error = result && 'error' in result ? t(`pages.settings.ai.search_${result.error}`) : undefined
  const title = t('pages.settings.ai.card_models')
  return (
    <Card
      title={title}
      collapsible
      defaultOpen={false}
      actions={
        models.length > 0 && (
          <span role="status" className={styles.count}>
            {query ? `${matches?.length ?? '–'} / ` : ''}
            {models.length}
          </span>
        )
      }
    >
      {!providerId ? (
        <p>{t('pages.settings.ai.empty_no_provider')}</p>
      ) : (
        <>
          <div className={styles.tools}>
            <SelectField
              label={t('pages.settings.ai.field_provider')}
              value={providerId}
              options={providers}
              onChange={onSelect}
            />
            <div className={styles.search}>
              <TextInput
                type="search"
                label={t('pages.settings.ai.search_models')}
                placeholder={t('pages.settings.ai.search_placeholder')}
                value={query}
                onChange={setQuery}
                error={error}
                spellCheck={false}
                autoComplete="off"
                onKeyDown={(event) => {
                  if (event.key === 'Escape' && !event.nativeEvent.isComposing) setQuery('')
                }}
              />
              <Button
                icon={Regex}
                aria-pressed={regex}
                className={styles.regex}
                onClick={() => setRegex(!regex)}
              >
                {t('pages.settings.ai.regex')}
              </Button>
            </div>
          </div>
          {modelsQuery.isPending && <Skeleton rows={2} />}
          {modelsQuery.isError && <Banner tone="danger">{modelsQuery.error.message}</Banner>}
          {modelsQuery.isSuccess && !models.length && <p>{t('pages.settings.ai.empty_models')}</p>}
          {models.length > 0 && result === null && <Skeleton rows={2} />}
          {models.length > 0 && matches?.length === 0 && (
            <p role="status">{t('pages.settings.ai.search_empty')}</p>
          )}
          {matches && matches.length > 0 && (
            <div className={styles.results} key={providerId}>
              <Table
                label={title}
                columns={[
                  t('pages.settings.ai.col_model_id'),
                  t('pages.settings.ai.col_model_name'),
                  t('pages.settings.ai.col_capability'),
                  t('pages.settings.ai.col_source'),
                  t('pages.settings.ai.col_available')
                ]}
              >
                {matches.map((hit) => {
                  const model = models[hit.index]!
                  return (
                    <tr key={model.modelId}>
                      <td>{highlight(model.modelId, hit.id)}</td>
                      <td>{highlight(model.displayName, hit.name)}</td>
                      <td>
                        {model.capabilities.map((cap) => t(`pages.settings.ai.capability.${cap}`)).join(', ')}
                      </td>
                      <td>
                        {t(
                          model.source === 'manual'
                            ? 'pages.settings.ai.source_manual'
                            : 'pages.settings.ai.source_listed'
                        )}
                      </td>
                      <td>
                        {t(model.available ? 'pages.settings.ai.available' : 'pages.settings.ai.unavailable')}
                      </td>
                    </tr>
                  )
                })}
              </Table>
            </div>
          )}
          <p>{t('pages.settings.ai.models_manual_missing')}</p>
        </>
      )}
    </Card>
  )
}
