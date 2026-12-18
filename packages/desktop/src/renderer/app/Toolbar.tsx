import { useEffect, useState, type ReactNode } from 'react'
import { useLocation, useNavigate } from 'react-router-dom'

import { IconButton } from '../design/components'
import { useTheme } from '../design/theme'
import { useI18n, useT } from '../i18n'
import { resolveRoute } from '../routes'
import { iconFor, type IconName } from './icons'
import styles from './Toolbar.module.css'

export interface ToolbarProps {
  readonly sidebarCollapsed: boolean
  readonly onToggleSidebar: () => void
  readonly onOpenPalette: () => void
  /** The search entry opens the palette until the search service lands. */
  readonly onOpenSearch: () => void
  /** Project switcher slot, filled by the project module in a later wave. */
  readonly projectSwitcher?: ReactNode
  readonly sessionAction?: ReactNode
}

const MODE_ICON: Record<string, IconName> = {
  light: 'sun',
  dark: 'moon',
  system: 'system'
}

/** The router stamps every entry it owns with a 0-based index. */
function historyIndex(): number {
  const state = window.history.state as { idx?: unknown } | null
  return typeof state?.idx === 'number' ? state.idx : 0
}

/**
 * Toolbar is the top bar: navigation, breadcrumb with the project switcher as
 * its middle crumb, then the global controls — search, palette, appearance and
 * language. Back and forward are disabled when there is nothing to go to.
 */
export function Toolbar({
  sidebarCollapsed,
  onToggleSidebar,
  onOpenPalette,
  onOpenSearch,
  projectSwitcher,
  sessionAction
}: ToolbarProps): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const location = useLocation()
  const theme = useTheme()
  const { language, available, setLanguage } = useI18n()

  const resolved = resolveRoute(location.pathname)
  const pageTitle = resolved === undefined ? t('app.name') : t(resolved.entry.titleKey)
  const projectScoped = resolved?.entry.scope === 'project'
  const ModeIcon = iconFor(MODE_ICON[theme.mode] ?? 'system')
  const SearchIcon = iconFor('search')
  const SeparatorIcon = iconFor('chevronRight')

  const [reach, setReach] = useState(() => ({ index: historyIndex(), max: historyIndex() }))
  useEffect(() => {
    const index = historyIndex()
    setReach((current) => ({ index, max: Math.max(current.max, index) }))
  }, [location.key])

  const nextLanguage =
    available.length === 0
      ? undefined
      : available[(available.findIndex((option) => option.tag === language) + 1) % available.length]

  return (
    <header className={styles.toolbar}>
      <div className={styles.left}>
        <div className={styles.nav}>
          <IconButton
            icon={iconFor('sidebar')}
            label={t('shell.topbar.toggle_sidebar')}
            size="sm"
            active={!sidebarCollapsed}
            onClick={onToggleSidebar}
          />
          <IconButton
            icon={iconFor('chevronLeft')}
            label={t('shell.topbar.back')}
            size="sm"
            disabled={reach.index <= 0}
            onClick={() => navigate(-1)}
          />
          <IconButton
            icon={iconFor('chevronRight')}
            label={t('shell.topbar.forward')}
            size="sm"
            disabled={reach.index >= reach.max}
            onClick={() => navigate(1)}
          />
        </div>

        <nav className={styles.breadcrumb} aria-label={t('components.breadcrumb.aria_label')}>
          <button type="button" className={styles.crumb} onClick={() => navigate('/')}>
            {t('app.name')}
          </button>
          <SeparatorIcon aria-hidden="true" className={styles.separator} strokeWidth={2} />
          {projectScoped && projectSwitcher !== undefined && (
            <>
              <span className={styles.slot}>{projectSwitcher}</span>
              <SeparatorIcon aria-hidden="true" className={styles.separator} strokeWidth={2} />
            </>
          )}
          <span className={styles.current} aria-current="page">
            {pageTitle}
          </span>
        </nav>

        {!projectScoped && projectSwitcher !== undefined && (
          <div className={styles.slotStandalone}>{projectSwitcher}</div>
        )}
      </div>

      <div className={styles.right}>
        {sessionAction}
        <button
          type="button"
          className={styles.search}
          aria-label={t('shell.topbar.search_label')}
          onClick={onOpenSearch}
        >
          <SearchIcon aria-hidden="true" strokeWidth={2} />
          <span className={styles.searchLabel}>{t('shell.topbar.search_text')}</span>
          <kbd className={styles.searchKey}>Ctrl K</kbd>
        </button>
        <IconButton icon={iconFor('command')} label={t('shell.palette.title')} size="sm" onClick={onOpenPalette} />
        <IconButton
          icon={ModeIcon}
          label={t('shell.topbar.theme_label')}
          tooltip={t('shell.topbar.theme_tooltip')}
          size="sm"
          onClick={theme.cycleMode}
        />
        <IconButton
          icon={iconFor('language')}
          label={t('settings.language.label')}
          tooltip={nextLanguage?.nativeName}
          size="sm"
          onClick={() => {
            if (nextLanguage !== undefined) setLanguage(nextLanguage.tag)
          }}
        />
      </div>
    </header>
  )
}