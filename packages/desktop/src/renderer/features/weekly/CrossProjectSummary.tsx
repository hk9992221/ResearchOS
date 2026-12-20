import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { useNavigate } from 'react-router-dom'
import type { Project, WeeklyReportView } from '@researchos/shared'
import { Button, Modal, SelectField, TextInput } from '../../design/components'
import { ipc } from '../../lib/ipc'
import { useT } from '../../i18n'
import { routeHref } from '../../routes'
import { weeklyApi } from './weekly-api'
import styles from './weekly.module.css'

interface SummaryRow { project:Project; reports:WeeklyReportView[]; error?:string }
async function listProjects(): Promise<Project[]> {
  const result:Project[] = []
  for(let offset=0;;offset+=100) {
    const page = await ipc.invoke('project.list',{includeArchived:true,limit:100,offset})
    result.push(...page)
    if(page.length < 100) return result
  }
}
async function readReports(project:Project, from:string, to:string): Promise<SummaryRow> {
  try {
    const reports:WeeklyReportView[] = []
    const seen = new Set<string>()
    for(let page = 1;;page++) {
      const result = await weeklyApi.reports({projectId:project.id,status:['confirmed'],to,page,pageSize:100,order:'period_start'})
      for(const item of result.items) {
        if(item.periodEnd < from || seen.has(item.reportId)) continue
        seen.add(item.reportId)
        const report = await weeklyApi.report(project.id,item.reportId)
        if(report.status === 'confirmed' && !report.deletedAt) reports.push(report)
      }
      if(page*result.pageSize >= result.total || !result.items.length) break
    }
    return {project,reports}
  } catch(error) { return {project,reports:[],error:String(error)} }
}

export function CrossProjectSummary({ open, onClose }: { open: boolean; onClose: () => void }): JSX.Element {
  const t = useT()
  const navigate = useNavigate()
  const projects = useQuery({ queryKey: ['weekly', 'summary-projects'], queryFn: listProjects, enabled: open })
  const [selected, setSelected] = useState<string[]>([])
  const [from, setFrom] = useState('')
  const [to, setTo] = useState('')
  const [kind, setKind] = useState('month')
  const [rows, setRows] = useState<SummaryRow[]>([])
  const [busy, setBusy] = useState(false)
  const title = t(
    kind === 'month'
      ? 'pages.weekly_review.summary_month'
      : kind === 'quarter'
        ? 'pages.weekly_review.summary_quarter'
        : 'pages.weekly_review.summary_meeting'
  )
  const message = (row: SummaryRow): string =>
    row.error ? t('pages.weekly_review.summary_unavailable') : t('pages.weekly_review.summary_missing')
  const markdown = (): string =>
    [
      '# ' + title,
      ...rows.flatMap((row) => [
        '## ' + row.project.name,
        ...(row.reports.length > 0
          ? row.reports.map(
              (report) =>
                '### ' +
                report.title +
                ' (' +
                report.periodStart +
                ' – ' +
                report.periodEnd +
                ')\n\n' +
                report.contentMd
            )
          : [message(row)])
      ])
    ].join('\n\n')
  function download(html: boolean): void {
    const escape = (value: string): string =>
      value.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;')
    const text = html
      ? '<!doctype html><html><meta charset="utf-8"><title>' +
        escape(title) +
        '</title><body><pre style="white-space:pre-wrap">' +
        escape(markdown()) +
        '</pre></body></html>'
      : markdown()
    const url = URL.createObjectURL(
      new Blob([text], { type: html ? 'text/html;charset=utf-8' : 'text/markdown;charset=utf-8' })
    )
    const anchor = document.createElement('a')
    anchor.href = url
    anchor.download = kind + (html ? '.html' : '.md')
    anchor.click()
    URL.revokeObjectURL(url)
  }
  async function preview(): Promise<void> {
    setBusy(true)
    try {
      const chosen = (projects.data ?? []).filter((project) => selected.includes(project.id))
      setRows(await Promise.all(chosen.map((project) => readReports(project, from, to))))
    } finally {
      setBusy(false)
    }
  }
  const canPreview = !busy && selected.length > 0 && from !== '' && to !== '' && from <= to
  const chooseProject = (id: string, checked: boolean): void => {
    setSelected((ids) => (checked ? [...ids, id] : ids.filter((current) => current !== id)))
    setRows([])
  }

  return (
    <Modal
      open={open}
      title={t('pages.weekly_review.summary_title')}
      onClose={onClose}
      width={560}
      footer={
        <>
          <Button disabled={busy || rows.length === 0} onClick={() => download(false)}>
            {t('pages.weekly_review.summary_markdown')}
          </Button>
          <Button disabled={busy || rows.length === 0} onClick={() => download(true)}>
            {t('pages.weekly_review.summary_html')}
          </Button>
          <Button
            variant="primary"
            disabled={!canPreview}
            aria-busy={busy ? true : undefined}
            onClick={() => void preview()}
          >
            {t('pages.weekly_review.summary_preview')}
          </Button>
        </>
      }
    >
      <div className={styles.dialogGrid}>
        <div className={styles.summaryFields}>
          <SelectField
            label={t('pages.weekly_review.summary_kind')}
            value={kind}
            onChange={(value) => {
              setKind(value)
              setRows([])
            }}
            options={[
              { value: 'month', label: t('pages.weekly_review.summary_month') },
              { value: 'quarter', label: t('pages.weekly_review.summary_quarter') },
              { value: 'meeting', label: t('pages.weekly_review.summary_meeting') }
            ]}
          />
          <TextInput
            label={t('pages.weekly_review.field_start')}
            type="date"
            value={from}
            onChange={(value) => {
              setFrom(value)
              setRows([])
            }}
          />
          <TextInput
            label={t('pages.weekly_review.field_end')}
            type="date"
            value={to}
            onChange={(value) => {
              setTo(value)
              setRows([])
            }}
          />
        </div>
        {projects.isError && (
          <p className={styles.emptyLine}>{t('pages.weekly_review.summary_unavailable')}</p>
        )}
        {projects.data !== undefined && (
          <div
            className={styles.projectGroup}
            role="group"
            aria-label={t('pages.weekly_review.summary_projects')}
          >
            <span className={styles.groupLabel}>{t('pages.weekly_review.summary_projects')}</span>
            <div className={styles.projectList}>
              {projects.data.map((project) => (
                <label key={project.id} className={styles.projectRow}>
                  <input
                    type="checkbox"
                    checked={selected.includes(project.id)}
                    onChange={(event) => chooseProject(project.id, event.target.checked)}
                  />
                  <span>{project.name}</span>
                </label>
              ))}
            </div>
          </div>
        )}
        {rows.map((row) => (
          <section key={row.project.id} className={styles.summaryProject}>
            <h3 className={styles.summaryProjectTitle}>{row.project.name}</h3>
            {row.reports.length > 0 ? (
              row.reports.map((report) => (
                <article key={report.reportId} className={styles.summaryReport}>
                  <button
                    type="button"
                    className={styles.linkButton}
                    onClick={() => {
                      const href = routeHref('weekly_report', {
                        projectId: row.project.id,
                        entityId: report.reportId
                      })
                      if (href) {
                        onClose()
                        navigate(href)
                      }
                    }}
                  >
                    {report.title} · {report.periodStart} – {report.periodEnd}
                  </button>
                  <pre className={styles.summaryBody}>{report.contentMd}</pre>
                </article>
              ))
            ) : (
              <p className={styles.emptyLine}>{message(row)}</p>
            )}
          </section>
        ))}
      </div>
    </Modal>
  )
}
