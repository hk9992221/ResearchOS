import { useLayoutEffect, useRef } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import {
  BookOpen, Download, HardDrive, PenLine, Search, Server, Settings2, SlidersHorizontal
} from 'lucide-react'

import { Page, PageHeader } from '../../design/components'
import { useT } from '../../i18n'
import type { RouteFeatureProps } from '../../routes'
import { AiTab } from './AiTab'
import { ExternalTab } from './ExternalTab'
import { McpTab } from './McpTab'
import { SearchTab } from './SearchTab'
import { SkillsTab } from './SkillsTab'
import { StorageTab } from './StorageTab'
import { UpdatePanel } from './UpdatePanel'
import { WorkspaceTab } from './WorkspaceTab'
import styles from './Settings.module.css'

const SECTIONS = [
  { id: 'workspace', key: 'pages.settings.general', icon: Settings2, panel: WorkspaceTab },
  { id: 'ai', key: 'pages.settings.tab_ai', icon: SlidersHorizontal, panel: AiTab },
  { id: 'skills', key: 'pages.settings.tab_skills', icon: PenLine, panel: SkillsTab },
  { id: 'external', key: 'pages.settings.tab_external', icon: BookOpen, panel: ExternalTab },
  { id: 'search', key: 'pages.settings.tab_search', icon: Search, panel: SearchTab },
  { id: 'mcp', key: 'pages.settings.tab_mcp', icon: Server, panel: McpTab },
  { id: 'storage', key: 'pages.settings.tab_storage', icon: HardDrive, panel: StorageTab },
  { id: 'updates', key: 'pages.settings.update.tab', icon: Download, panel: () => <UpdatePanel showToken /> }
] as const

export default function SettingsPage(_props: RouteFeatureProps): JSX.Element {
  const t = useT()
  const [params] = useSearchParams()
  const active = SECTIONS.find(section => section.id === params.get('tab')) ?? SECTIONS[0]
  const Panel = active.panel
  const top = useRef<HTMLDivElement>(null)

  useLayoutEffect(() => {
    top.current?.scrollIntoView?.({ block: 'start' })
  }, [active])

  return (
    <div className={styles.settings} ref={top}>
      <Page>
        <PageHeader title={t('pages.settings.title')} />
        <div className={styles.layout}>
          <nav className={styles.nav} aria-label={t('pages.settings.title')}>
            {SECTIONS.map(({ id, key, icon: Icon }) => (
              <Link
                key={id}
                to={{ search: '?tab=' + id }}
                replace
                aria-current={id === active.id ? 'page' : undefined}
              >
                <Icon aria-hidden />
                {t(key)}
              </Link>
            ))}
          </nav>
          <div className={styles.panel} role="region" aria-label={t(active.key)}>
            <Panel />
          </div>
        </div>
      </Page>
    </div>
  )
}
