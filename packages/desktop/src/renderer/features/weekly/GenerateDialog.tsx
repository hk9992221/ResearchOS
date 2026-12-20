import { useEffect, useRef, useState } from 'react'
import { ChevronLeft, ChevronRight } from 'lucide-react'
import { useQuery, useQueryClient } from '@tanstack/react-query'

import { AppError, AppErrorCode, type Period } from '@researchos/shared'

import {
  Banner,
  Button,
  Modal,
  ProgressBar,
  Segmented,
  SwitchField,
  TextInput
} from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { queryKeys } from '../../lib/query'
import { SkillPicker } from './SkillPicker'
import { weeklyApi, weeklyKeys } from './weekly-api'
import { weeklyErrorView } from './weekly-errors'
import {
  addDays,
  isCalendarDate,
  periodAround,
  periodDays,
  periodLabel,
  previousPeriod,
  todayInZone
} from './weekly-format'
import styles from './weekly.module.css'

type Mode = 'manual' | 'harness' | 'ai'

interface JobView {
  readonly jobId: string
  readonly percent: number
  readonly stage: string
  readonly failed: boolean
  readonly error?: string
}

export interface GenerateDialogProps {
  readonly open: boolean
  readonly projectId: string
  readonly onClose: () => void
  readonly onGenerated: (reportId: string) => void
}

/**
 * GenerateDialog creates one period's report: the week comes from the shared
 * preferences (week start + timezone), an existing report is reported before
 * anything is written, and the AI path runs as a job whose progress is shown
 * here while the shell's task strip shows the same job.
 */
export function GenerateDialog({
  open,
  projectId,
  onClose,
  onGenerated
}: GenerateDialogProps): JSX.Element {
  const t = useT()
  const queryClient = useQueryClient()

  const [mode, setMode] = useState<Mode>('manual')
  const [markdown, setMarkdown] = useState('')
  const [copied, setCopied] = useState(false)
  const [start, setStart] = useState('')
  const [end, setEnd] = useState('')
  const [overwrite, setOverwrite] = useState(false)
  const [skillId, setSkillId] = useState('')
  const [busy, setBusy] = useState(false)
  const [job, setJob] = useState<JobView | null>(null)
  const [actionError, setActionError] = useState<unknown>(null)

  const seeded = useRef(false)
  const periodRef = useRef<Period>({ start: '', end: '' })
  const jobIdRef = useRef<string | null>(null)
  const settledRef = useRef(false)

  const preferencesQuery = useQuery({
    queryKey: weeklyKeys.preferences,
    queryFn: weeklyApi.preferences,
    enabled: open
  })
  const skillsQuery = useQuery({
    queryKey: weeklyKeys.skills,
    queryFn: weeklyApi.skills,
    enabled: open && mode !== 'manual'
  })
  const periodsQuery = useQuery({
    queryKey: weeklyKeys.periods(projectId),
    queryFn: () => weeklyApi.periods(projectId),
    enabled: open
  })

  const weekStartsOn = preferencesQuery.data?.weekStartsOn ?? 1
  const timeZone = periodsQuery.data?.[0]?.timeZone ?? preferencesQuery.data?.timezone ?? 'UTC'

  // A fresh dialog seeds its period from the configured week, never from a
  // hardcoded Monday.
  useEffect(() => {
    if (!open) {
      seeded.current = false
      jobIdRef.current = null
      settledRef.current = false
      setJob(null)
      setBusy(false)
      setActionError(null)
      setOverwrite(false)
      setSkillId('')
      setMode('manual')
      setMarkdown('')
      setCopied(false)
      return
    }
    if (seeded.current || preferencesQuery.isPending || periodsQuery.isPending) return
    seeded.current = true
    const current = periodAround(todayInZone(timeZone), weekStartsOn)
    setStart(current.start)
    setEnd(current.end)
  }, [open, preferencesQuery.isPending, periodsQuery.isPending, timeZone, weekStartsOn])

  const period: Period = { start, end }
  const days = periodDays(period)
  const periodValid = isCalendarDate(start) && isCalendarDate(end) && days >= 1 && days <= 366
  const today = todayInZone(timeZone)
  const current = periodAround(today, weekStartsOn)
  const shortcuts = [
    { label: t('pages.weekly_review.period_previous'), period: previousPeriod(current) },
    { label: t('pages.weekly_review.period_current'), period: current },
    { label: t('pages.weekly_review.last_seven'), period: { start: addDays(today, -6), end: today } }
  ]
  const occupied = periodsQuery.data?.find(
    (entry) => entry.reportId != null && entry.periodStart === start && entry.periodEnd === end
  )
  const existingReportId = occupied?.reportId
  const needsOverwrite = mode === 'ai' && occupied?.status === 'draft'
  const canSubmit = periodValid && !busy &&
    (mode === 'harness' || !occupied || (needsOverwrite && overwrite))
  const request = t('pages.weekly_review.harness_request', {
    args: JSON.stringify({
      project_id: projectId, period_start: start, period_end: end,
      ...(skillId ? { skill_id: skillId } : {})
    })
  })
  const choosePeriod = (next: Period): void => {
    setStart(next.start)
    setEnd(next.end)
    setOverwrite(false)
    setCopied(false)
    setActionError(null)
    setJob(null)
  }
  const shift = (offset: number): void => {
    choosePeriod({ start: addDays(start, offset), end: addDays(end, offset) })
  }

  const resolveGenerated = async (target: Period): Promise<void> => {
    try {
      const page = await weeklyApi.reports({
        projectId,
        from: target.start,
        to: target.end,
        pageSize: 50
      })
      const created = page.items.find(
        (item) =>
          item.periodStart === target.start && item.periodEnd === target.end && item.deletedAt === null
      )
      if (created === undefined) throw new AppError(AppErrorCode.NotFound, 'report missing')
      await queryClient.invalidateQueries({ queryKey: queryKeys.weekly.all(projectId) })
      setBusy(false)
      onGenerated(created.reportId)
    } catch (error) {
      setActionError(error)
      setBusy(false)
    }
  }

  // Job events are filtered by the id this dialog started; the shell's own
  // task strip receives the same events and paints them independently.
  useEffect(() => {
    if (!open) return
    const offProgress = ipc.on('job.progress', (event) => {
      if (jobIdRef.current !== event.jobId) return
      setJob((current) =>
        current === null ? current : { ...current, percent: event.percent, stage: event.stage }
      )
    })
    const offDone = ipc.on('job.done', (event) => {
      if (jobIdRef.current !== event.jobId || settledRef.current) return
      if (event.state === 'succeeded') {
        settledRef.current = true
        setJob((current) => (current === null ? current : { ...current, percent: 100 }))
        void resolveGenerated(periodRef.current)
        return
      }
      settledRef.current = true
      setJob((current) =>
        current === null
          ? current
          : {
              ...current,
              failed: true,
              error: event.error?.message ?? t('pages.weekly_review.gen_failed_title')
            }
      )
      setBusy(false)
    })
    return () => {
      offProgress()
      offDone()
    }
  }, [open, projectId, t, queryClient])

  const submit = async (): Promise<void> => {
    setActionError(null)
    if (!canSubmit) return
    if (mode === 'harness') {
      try {
        await navigator.clipboard.writeText(request)
        setCopied(true)
      } catch {
        setActionError(new Error(t('pages.weekly_review.copy_manually')))
      }
      return
    }
    periodRef.current = period
    setBusy(true)
    settledRef.current = false
    try {
      if (mode === 'manual') {
        const view = await weeklyApi.create({
          projectId,
          period,
          ...(markdown.trim() ? { contentMd: markdown } : { skeleton: true })
        })
        await queryClient.invalidateQueries({ queryKey: queryKeys.weekly.all(projectId) })
        setBusy(false)
        onGenerated(view.reportId)
        return
      }
      const ref = await weeklyApi.generate({
        projectId,
        period,
        includeAI: true,
        replace: needsOverwrite && overwrite,
        ...(skillId === '' ? {} : { skillId })
      })
      jobIdRef.current = ref.jobId
      setJob({
        jobId: ref.jobId,
        percent: 0,
        stage: t('pages.weekly_review.stage_collect'),
        failed: false
      })
      // The job starts in the main process before this reply arrives, so its
      // terminal event may already have been published. Read the snapshot once
      // to close that window; later progress/done events are listened for.
      const snapshot = await weeklyApi.job(ref.jobId).catch(() => null)
      if (snapshot !== null && !settledRef.current) {
        if (snapshot.state === 'succeeded') {
          settledRef.current = true
          setJob((current) => (current === null ? current : { ...current, percent: 100 }))
          await resolveGenerated(periodRef.current)
        } else if (snapshot.state === 'failed' || snapshot.state === 'cancelled') {
          settledRef.current = true
          setJob((current) =>
            current === null
              ? current
              : {
                  ...current,
                  failed: true,
                  error: snapshot.error?.message ?? t('pages.weekly_review.gen_failed_title')
                }
          )
          setBusy(false)
        } else {
          setJob((current) =>
            current === null
              ? current
              : { ...current, percent: snapshot.progress, stage: snapshot.stage }
          )
        }
      }
    } catch (error) {
      setActionError(error)
      setBusy(false)
    }
  }

  const errorView = actionError === null ? null : weeklyErrorView(actionError)
  const def = skillsQuery.data

  return (
    <Modal
      open={open}
      title={t('pages.weekly_review.gen_title')}
      onClose={() => { if (!busy) onClose() }}
      escapeCloses={!busy}
      width={620}
      footer={
        <>
          <Button variant="secondary" onClick={onClose} disabled={busy}>
            {t('pages.weekly_review.gen_close')}
          </Button>
          <Button
            variant="primary"
            onClick={() => void submit()}
            disabled={!canSubmit}
            aria-busy={busy ? true : undefined}
          >
            {mode === 'harness'
              ? t(copied ? 'pages.weekly_review.copied' : 'pages.weekly_review.copy_request')
              : mode === 'manual'
                ? t(markdown.trim() ? 'pages.weekly_review.add_draft' : 'pages.weekly_review.start_writing')
                : t('pages.weekly_review.btn_generate_run')}
          </Button>
        </>
      }
    >
      <div className={styles.dialogGrid}>
        <fieldset className={styles.creationFields} disabled={busy || preferencesQuery.isPending || periodsQuery.isPending}>
          <div className={styles.tabsRow}>
            <Segmented
              label={t('pages.weekly_review.writing_mode')}
              items={[
                { id: 'manual', label: t('pages.weekly_review.manual') },
                { id: 'harness', label: 'Harness' },
                { id: 'ai', label: t('pages.weekly_review.builtin_ai') }
              ]}
              value={mode}
              onChange={(id) => {
                setMode(id === 'ai' || id === 'harness' ? id : 'manual')
                setOverwrite(false)
                setActionError(null)
                setJob(null)
                setCopied(false)
              }}
            />
            <div className={styles.row}>
              {shortcuts.map(({ label, period: range }) => (
                <Button key={label} size="sm" variant="ghost"
                  aria-pressed={start === range.start && end === range.end}
                  onClick={() => choosePeriod(range)}>{label}</Button>
              ))}
            </div>
          </div>
          <div className={styles.periodFields}>
            <Button icon={ChevronLeft} variant="ghost" aria-label={t('pages.weekly_review.shift_back')}
              disabled={!periodValid} onClick={() => shift(-7)} />
            <TextInput
              label={t('pages.weekly_review.field_start')}
              type="date"
              value={start}
              onChange={(value) => choosePeriod({
                start: value,
                end: isCalendarDate(value) && (days === 7 || !end || end < value) ? addDays(value, 6) : end
              })}
            />
            <TextInput
              label={t('pages.weekly_review.field_end')}
              type="date"
              value={end}
              onChange={(value) => choosePeriod({ start, end: value })}
            />
            <Button icon={ChevronRight} variant="ghost" aria-label={t('pages.weekly_review.shift_forward')}
              disabled={!periodValid} onClick={() => shift(7)} />
          </div>
          <div className={styles.tabsRow}>
            <span className={styles.mono} role="status">
              {periodValid
                ? [days === 7 && start === periodAround(start, weekStartsOn).start
                    ? periodLabel(start, weekStartsOn) : '', t('pages.weekly_review.days', { days }), timeZone]
                    .filter(Boolean).join(' · ')
                : t('pages.weekly_review.toast_period_invalid')}
            </span>
            {existingReportId && (
              <Button size="sm" onClick={() => onGenerated(existingReportId)}>
                {t(occupied?.status === 'confirmed' ? 'pages.weekly_review.open_confirmed' : 'pages.weekly_review.open_draft')}
              </Button>
            )}
          </div>
          {mode === 'manual' ? (
            <textarea className={styles.markdownInput} rows={8}
              aria-label={t('pages.weekly_review.manual')}
              placeholder={t('pages.weekly_review.paste_hint')}
              value={markdown} onChange={(event) => setMarkdown(event.target.value)} />
          ) : (
            <SkillPicker
              skills={def}
              value={skillId}
              onChange={(id) => { setSkillId(id); setCopied(false) }}
              disabled={busy}
            />
          )}
          {mode === 'harness' && periodValid && (
            <textarea className={styles.markdownInput} rows={6} readOnly
              aria-label={t('pages.weekly_review.copy_request')} value={request}
              onFocus={(event) => event.target.select()} />
          )}
          {needsOverwrite && (
            <SwitchField
              label={t('pages.weekly_review.preview_overwrite')}
              checked={overwrite}
              onChange={setOverwrite}
              description={t('pages.weekly_review.preview_overwrite_desc')}
            />
          )}
        </fieldset>
        {job !== null && (
          <div className={styles.previewBox}>
            <ProgressBar value={job.percent} label={t('pages.weekly_review.gen_title')} />
            <span>{job.stage}</span>
            {job.failed && (
              <Banner tone="danger" title={t('pages.weekly_review.gen_failed_title')}>
                {job.error}
              </Banner>
            )}
          </div>
        )}
        {errorView !== null && (
          <Banner tone="danger" title={t(errorView.labelKey)}>
            <span className={styles.errorMessage}>{errorView.message}</span>
          </Banner>
        )}
      </div>
    </Modal>
  )
}
