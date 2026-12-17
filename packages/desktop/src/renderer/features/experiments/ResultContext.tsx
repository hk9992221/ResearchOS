import { useQuery } from '@tanstack/react-query'
import { Link } from 'react-router-dom'

import type { EvidenceSourceType, TargetRef } from '@researchos/shared'

import { Badge, Card, ErrorState, Row, Rows, Skeleton } from '../../design/components'
import { useT } from '../../i18n'
import { routeHref } from '../../routes'
import { evidenceHref } from '../ideas/evidence-link'
import { SOURCE_KEY } from '../ideas/model'
import { experimentsApi } from './api'
import styles from './experiments.module.css'

/** Project context includes evidence for related ideas, even when another source supplied it. */
export function ResultContext({ projectId, target }: {
  readonly projectId: string
  readonly target: TargetRef
}): JSX.Element | null {
  const t = useT()
  const query = useQuery({
    queryKey: ['project', projectId, 'context', target.kind, target.id],
    queryFn: () => experimentsApi.context(projectId, target)
  })
  if (query.isPending) return <Skeleton rows={2} />
  if (query.isError) {
    return (
      <ErrorState
        title={t('pages.experiments.links_failed')}
        message={query.error.message}
        onRetry={() => void query.refetch()}
        retryLabel={t('pages.experiments.btn_refresh')}
      />
    )
  }

  const { ideas, evidences, papers } = query.data
  if (ideas.length + evidences.length + papers.length === 0) return null
  const links = (kind: 'idea' | 'paper', items: { id: string; title: string }[]): JSX.Element => (
    <div className={styles.sectionSources}>
      {items.map(({ id, title }) => {
        const href = routeHref(kind, { projectId, entityId: id })
        return href === undefined ? <span key={id}>{title || id}</span> : (
          <Link className={styles.crumbLink} key={id} to={href}>{title || id}</Link>
        )
      })}
    </div>
  )

  return (
    <Card title={t('pages.experiments.result_links')}>
      <Rows>
        {ideas.length > 0 && (
          <Row label={t('pages.experiments.card_ideas')} value={links('idea', ideas)} />
        )}
        {evidences.length > 0 && (
          <Row
            label={t('pages.ideas.tab_evidence')}
            value={
              <div className={styles.metricList}>
                {evidences.map((item) => {
                  const href = evidenceHref(projectId, item.ideaId, item.id)
                  const support = item.direction === 'support'
                  const sourceKey = SOURCE_KEY[item.source.type as EvidenceSourceType]
                  return (
                    <div className={styles.badges} key={item.id}>
                      {sourceKey && <Badge tone="neutral">{t(sourceKey)}</Badge>}
                      <Badge tone={support ? 'success' : 'warning'}>
                        {t(support ? 'pages.ideas.direction_support' : 'pages.ideas.direction_oppose')}
                      </Badge>
                      {!item.confirmed && <Badge tone="neutral">{t('pages.ideas.draft_marker')}</Badge>}
                      {href === undefined ? item.content : (
                        <Link
                          className={styles.crumbLink}
                          to={href}
                        >
                          {item.content}
                        </Link>
                      )}
                    </div>
                  )
                })}
              </div>
            }
          />
        )}
        {papers.length > 0 && (
          <Row label={t('pages.experiments.related_papers')} value={links('paper', papers)} />
        )}
      </Rows>
    </Card>
  )
}
