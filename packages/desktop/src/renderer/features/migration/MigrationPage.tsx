import { useEffect, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'

import type { MigratePlan, MigrateProgress } from '@researchos/shared'

import {
  Banner,
  Button,
  Card,
  Page,
  PageHeader,
  ProgressBar,
  Row,
  Rows,
  Skeleton,
  TextInput
} from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { queryKeys } from '../../lib/query'
import styles from './MigrationPage.module.css'

function bytes(value: number): string {
  if (value < 1024) return `${value} B`
  const units = ['KiB', 'MiB', 'GiB', 'TiB']
  let size = value / 1024
  let index = 0
  while (size >= 1024 && index < units.length - 1) {
    size /= 1024
    index += 1
  }
  return `${size.toFixed(1)} ${units[index]}`
}

/** Workspace copy-migration: plan → copy/verify/commit progress → cancel. */
export default function MigrationPage(): JSX.Element {
  const t = useT()
  const client = useQueryClient()
  const [target, setTarget] = useState('')
  const [plan, setPlan] = useState<MigratePlan | null>(null)
  const [jobId, setJobId] = useState<string | null>(null)
  const [progress, setProgress] = useState<MigrateProgress | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [busyAction, setBusyAction] = useState<'choose' | 'plan' | 'start' | null>(null)
  const busy = busyAction !== null

  const changeTarget = (value: string): void => {
    setTarget(value)
    setPlan(null)
    setProgress(null)
    setError(null)
  }

  const choose = async (): Promise<void> => {
    setError(null)
    setBusyAction('choose')
    try {
      const picked = await ipc.invoke('app.pickFolder', {
        title: t('pages.migration.field_target_label')
      })
      if (!picked.canceled && picked.paths[0] !== undefined) changeTarget(picked.paths[0])
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusyAction(null)
    }
  }

  const makePlan = async (): Promise<void> => {
    setError(null)
    setProgress(null)
    setPlan(null)
    setBusyAction('plan')
    try {
      setPlan(await ipc.invoke('workspace.migrate.plan', { targetRoot: target }))
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusyAction(null)
    }
  }

  const start = async (): Promise<void> => {
    if (!plan?.canProceed) return
    setError(null)
    setBusyAction('start')
    setPlan(null)
    setTarget(plan.targetRoot)
    try {
      const job = await ipc.invoke('workspace.migrate.start', { targetRoot: plan.targetRoot })
      setJobId(job.jobId)
      setProgress(null)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusyAction(null)
    }
  }

  const cancel = async (): Promise<void> => {
    if (jobId === null) return
    try {
      await ipc.invoke('workspace.migrate.cancel', { jobId })
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    }
  }

  useEffect(() => {
    if (jobId === null) return
    let cancelled = false
    let timer: ReturnType<typeof setTimeout> | undefined
    const tick = async (): Promise<void> => {
      try {
        const next = await ipc.invoke('workspace.migrate.progress', { jobId })
        if (cancelled) return
        setProgress(next)
        if (next.state === 'succeeded' || next.state === 'failed' || next.state === 'cancelled') {
          setJobId(null)
          void client.invalidateQueries({ queryKey: queryKeys.workspace.all })
          void client.invalidateQueries({ queryKey: queryKeys.config })
          return
        }
        timer = setTimeout(() => void tick(), 500)
      } catch (cause) {
        if (cancelled) return
        setError(cause instanceof Error ? cause.message : String(cause))
        setJobId(null)
      }
    }
    void tick()
    return () => {
      cancelled = true
      clearTimeout(timer)
    }
  }, [client, jobId])

  const running = jobId !== null
  const percent =
    progress !== null && progress.totalBytes > 0
      ? (progress.processedBytes / progress.totalBytes) * 100
      : 0

  return (
    <Page>
      <PageHeader title={t('pages.migration.title')} />
      {error !== null && <Banner tone="danger">{error}</Banner>}
      {progress?.state === 'failed' && (
        <Banner tone="danger" title={t('pages.migration.banner_failed')}>{progress.error}</Banner>
      )}
      {progress?.state === 'succeeded' && (
        <Banner tone="success">
          {t('pages.migration.done_message', { path: target })}
        </Banner>
      )}
      <Card title={t('pages.migration.card_new_location')}>
        <div className={styles.fieldRow}>
          <div className={styles.fieldGrow}>
            <TextInput
              label={t('pages.migration.field_target_label')}
              value={target}
              onChange={changeTarget}
              disabled={busy || running}
              hint={t('pages.migration.field_target_desc')}
            />
          </div>
          <Button
            variant="secondary"
            loading={busyAction === 'choose'}
            onClick={() => void choose()}
            disabled={busy || running}
          >
            {t('pages.migration.btn_browse')}
          </Button>
        </div>
        <div className={styles.actions}>
          <Button
            variant="secondary"
            loading={busyAction === 'plan'}
            onClick={() => void makePlan()}
            disabled={target === '' || busy || running}
          >
            {t('pages.migration.btn_plan')}
          </Button>
        </div>
      </Card>

      {running && (
        <Card title={t('pages.migration.card_migrating')}>
          {progress === null ? (
            <Skeleton />
          ) : (
            <div className={styles.progress}>
              <ProgressBar value={percent} label={progress.currentStep} />
              <span className={styles.progressStep}>{progress.currentStep}</span>
              <span className={styles.progressBytes}>
                {t('pages.migration.progress_bytes', {
                  done: bytes(progress.processedBytes),
                  total: bytes(progress.totalBytes)
                })}
              </span>
            </div>
          )}
          <div className={styles.actions}>
            <Button variant="danger" onClick={() => void cancel()}>
              {t('pages.migration.btn_cancel')}
            </Button>
          </div>
        </Card>
      )}

      {plan !== null && (
        <Card title={t('pages.migration.card_plan')}>
          <p className={styles.planPath}>
            {t('pages.migration.plan_paths', { source: plan.sourceRoot, target: plan.targetRoot })}
          </p>
          <Rows>
            <Row label={t('pages.migration.row_required')} value={bytes(plan.requiredBytes)} />
            <Row label={t('pages.migration.row_free')} value={bytes(plan.freeBytes)} />
          </Rows>
          <p className={styles.planMeta}>
            {t('pages.migration.row_items', { count: plan.items.length })}
          </p>
          {plan.warnings.map((warning) => (
            <Banner key={warning} tone="warning">
              {warning}
            </Banner>
          ))}
          {!plan.canProceed && <Banner tone="danger">{t('pages.migration.banner_target_blocked')}</Banner>}
          <div className={styles.actions}>
            <Button
              variant="primary"
              loading={busyAction === 'start'}
              onClick={() => void start()}
              disabled={!plan.canProceed || busy || running}
            >
              {t('pages.migration.btn_start')}
            </Button>
          </div>
        </Card>
      )}
    </Page>
  )
}
