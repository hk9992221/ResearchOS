import { useId, useState, type ReactNode } from 'react'
import { ChevronDown, type LucideIcon } from 'lucide-react'
import { readStorage, writeStorage } from '../lib/storage'
import { useLocation, useNavigate } from 'react-router-dom'

import type { PluginInfo } from '@researchos/shared'

import { useT } from '../i18n'
import { ROUTE_REGISTRY, resolveRoute, routeHref, type RouteEntry, type RouteKind } from '../routes'
import { ICONS, iconFor, type IconName } from './icons'
import type { PaletteProject } from './commands'
import styles from './Sidebar.module.css'

export interface SidebarPluginEntry {
  readonly pluginId: string
  readonly contributionId: string
  readonly title: string
  readonly icon?: string
  readonly entry: string
  readonly scope: 'workspace' | 'project'
}

/**
 * The enabled contributions the sidebar may show. A contribution that names
 * scopes is hidden the moment any of them is revoked; omitted scopes inherit
 * nothing beyond the enabled check.
 */
export function sidebarPluginEntries(plugins: readonly PluginInfo[]): SidebarPluginEntry[] {
  const entries: SidebarPluginEntry[] = []
  for (const plugin of plugins) {
    if (!plugin.enabled) continue
    for (const contribution of plugin.contributions.sidebar ?? []) {
      const required = contribution.permissions ?? []
      if (!required.every((permission) => plugin.granted.includes(permission))) continue
      entries.push({
        pluginId: plugin.id,
        contributionId: contribution.id,
        title: contribution.title,
        ...(contribution.icon === undefined ? {} : { icon: contribution.icon }),
        entry: contribution.entry,
        scope: contribution.scope ?? 'project'
      })
    }
  }
  return entries
}

export interface SidebarProps {
  readonly project: PaletteProject | null
  readonly collapsed: boolean
  readonly workspaceName: string
  /** Counts keyed by route kind (for example the recycle bin). */
  readonly badges?: Partial<Record<RouteKind, string | number>>
  /** Enabled plugin contributions whose declared scopes are all granted. */
  readonly pluginEntries?: readonly SidebarPluginEntry[]
}

interface NavEntryProps {
  readonly entry: RouteEntry
  readonly href: string
  readonly active: boolean
  readonly collapsed: boolean
  readonly badge?: string | number
}

function NavEntry({ entry, href, active, collapsed, badge }: NavEntryProps): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const label = t(entry.titleKey)
  const Icon = iconFor(entry.icon)
  return (
    <button
      type="button"
      className={[styles.item, active ? styles.active : ''].join(' ')}
      aria-current={active ? 'page' : undefined}
      aria-label={collapsed ? label : undefined}
      title={collapsed ? label : undefined}
      data-kind={entry.kind}
      onClick={() => navigate(href)}
    >
      <Icon aria-hidden="true" className={styles.icon} strokeWidth={2} />
      {!collapsed && <span className={styles.label}>{label}</span>}
      {!collapsed && badge !== undefined && <span className={styles.badge}>{badge}</span>}
    </button>
  )
}

/**
 * Sidebar is the application navigation: the workspace mark, the global
 * entries, the module entries of the open project under its name, and the
 * system entries pinned to the bottom. Folding hides the labels but keeps
 * icons, names and tooltips; the selected destination is marked for
 * assistive tech.
 */
function pluginIcon(name: string | undefined): LucideIcon {
  if (name !== undefined && name in ICONS) return ICONS[name as IconName]
  return ICONS.pluginMarket
}

function PluginNavEntry({
  entry,
  href,
  active,
  collapsed
}: {
  readonly entry: SidebarPluginEntry
  readonly href: string
  readonly active: boolean
  readonly collapsed: boolean
}): JSX.Element {
  const navigate = useNavigate()
  const Icon = pluginIcon(entry.icon)
  return (
    <button
      type="button"
      className={[styles.item, active ? styles.active : ''].join(' ')}
      aria-current={active ? 'page' : undefined}
      aria-label={collapsed ? entry.title : undefined}
      title={collapsed ? entry.title : undefined}
      data-plugin={entry.pluginId}
      onClick={() => navigate(href)}
    >
      <Icon aria-hidden="true" className={styles.icon} strokeWidth={2} />
      {!collapsed && <span className={styles.label}>{entry.title}</span>}
    </button>
  )
}

function ProjectGroup({ project, collapsed, header, children }: {
  project: PaletteProject
  collapsed: boolean
  header: ReactNode
  children: ReactNode
}) {
  const t = useT()
  const id = useId()
  const key = 'researchos.sidebar.project.' + project.id
  const [expanded, setExpanded] = useState(() => readStorage(key) !== 'closed')
  const label = t(expanded ? 'shell.nav.collapse_project' : 'shell.nav.expand_project')
  return <>
    {collapsed ? header : (
      <div className={styles.projectHeader}>
        {header}
        <button type="button" className={styles.toggle} title={label} aria-label={label}
          aria-controls={id} aria-expanded={expanded} onClick={() => {
            writeStorage(key, expanded ? 'closed' : 'open')
            setExpanded(!expanded)
          }}>
          <ChevronDown size={16} aria-hidden="true" />
        </button>
      </div>
    )}
    <div id={id} hidden={!collapsed && !expanded} className={styles.subGroup}>
      {!collapsed && <p className={styles.subGroupLabel} title={project.name}>{project.name}</p>}
      {children}
    </div>
  </>
}

export function Sidebar({
  project,
  collapsed,
  workspaceName,
  badges,
  pluginEntries = []
}: SidebarProps): JSX.Element {
  const t = useT()
  const location = useLocation()
  const navigate = useNavigate()
  const resolved = resolveRoute(location.pathname)

  const isActive = (entry: RouteEntry): boolean =>
    resolved !== undefined &&
    (resolved.entry.kind === entry.kind || resolved.entry.parent === entry.kind)

  const visible = (entry: RouteEntry): boolean =>
    entry.nav && (entry.scope === 'global' || project !== null)

  const workspace = ROUTE_REGISTRY.filter((entry) => entry.group === 'workspace' && visible(entry))
  const projectItems = ROUTE_REGISTRY.filter((entry) => entry.group === 'project' && visible(entry))
  const system = ROUTE_REGISTRY.filter((entry) => entry.group === 'system' && visible(entry))

  const workspacePlugins = pluginEntries.filter((entry) => entry.scope === 'workspace')
  const projectPlugins = project === null
    ? []
    : pluginEntries.filter((entry) => entry.scope === 'project')
  const pluginHref = (entry: SidebarPluginEntry): string | undefined =>
    project === null || entry.scope === 'workspace'
      ? `/plugins/${encodeURIComponent(entry.pluginId)}/${encodeURIComponent(entry.contributionId)}`
      : `/projects/${encodeURIComponent(project.id)}/plugins/${encodeURIComponent(entry.pluginId)}/${encodeURIComponent(entry.contributionId)}`
  const renderPlugin = (entry: SidebarPluginEntry): JSX.Element => {
    const href = pluginHref(entry) ?? '/'
    return (
      <PluginNavEntry
        key={`${entry.pluginId}:${entry.contributionId}`}
        entry={entry}
        href={href}
        active={location.pathname === href}
        collapsed={collapsed}
      />
    )
  }

  const renderEntry = (entry: RouteEntry): JSX.Element => {
    const href = routeHref(entry.kind, { projectId: project?.id ?? undefined })
    return (
      <NavEntry
        key={entry.kind}
        entry={entry}
        href={href ?? '/'}
        active={isActive(entry)}
        collapsed={collapsed}
        badge={badges?.[entry.kind]}
      />
    )
  }

  const WorkspaceIcon = iconFor('overview')

  return (
    <nav
      className={[styles.sidebar, collapsed ? styles.collapsed : ''].join(' ')}
      aria-label={t('app.name')}
      data-collapsed={collapsed ? 'true' : 'false'}
    >
      <button
        type="button"
        className={styles.brand}
        aria-label={workspaceName}
        title={collapsed ? workspaceName : undefined}
        onClick={() => navigate('/')}
      >
        <span className={styles.brandMark}>
          <WorkspaceIcon aria-hidden="true" strokeWidth={2} />
        </span>
        {!collapsed && <span className={styles.brandName}>{workspaceName}</span>}
      </button>

      <div className={styles.group}>
        {!collapsed && <p className={styles.sectionLabel}>{t('shell.nav.section_workspace')}</p>}
        {workspace.map(entry =>
          entry.kind === 'projects' && project && (projectItems.length || projectPlugins.length)
            ? <ProjectGroup key={project.id} project={project} collapsed={collapsed} header={renderEntry(entry)}>
                {projectItems.map(renderEntry)}
                {projectPlugins.map(renderPlugin)}
              </ProjectGroup>
            : renderEntry(entry)
        )}
        {workspacePlugins.map(renderPlugin)}
      </div>

      <div className={styles.spacer} />

      <div className={[styles.group, styles.groupSystem].join(' ')}>
        {!collapsed && <p className={styles.sectionLabel}>{t('shell.nav.section_system')}</p>}
        {system.map(renderEntry)}
      </div>
    </nav>
  )
}