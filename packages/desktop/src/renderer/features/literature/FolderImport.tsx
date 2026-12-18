import { useState } from 'react'
import type { ImportReport } from '@researchos/shared'
import { iconFor } from '../../app/icons'
import { Banner, Button, Modal, ProgressBar } from '../../design/components'
import { useT } from '../../i18n'
import { literatureApi } from './api'
import styles from './literature.module.css'

export function FolderImport({ projectId, folderId, disabled, onComplete }: {
  projectId: string
  folderId?: string
  disabled: boolean
  onComplete: (root?: string) => void
}) {
  const t = useT()
  const [busy, setBusy] = useState(false)
  const [open, setOpen] = useState(false)
  const [failure, setFailure] = useState('')
  const [report, setReport] = useState<ImportReport | null>(null)

  const start = async () => {
    if (busy || disabled) return
    setBusy(true)
    setFailure('')
    setReport(null)
    try {
      const started = await literatureApi.importFolder(projectId, folderId)
      if (!started) return
      setOpen(true)
      for (;;) {
        const next = await literatureApi.importReport(started.jobId)
        setReport(next)
        if (next.state !== 'running' && next.state !== 'queued') {
          if (next.state === 'failed') setFailure(next.error || t('pages.literature.toast_import_fail'))
          onComplete(next.rootFolderId)
          break
        }
        await new Promise((resolve) => window.setTimeout(resolve, 350))
      }
    } catch (cause) {
      setOpen(true)
      setFailure(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusy(false)
    }
  }

  return (
    <>
      <Button variant="secondary" icon={iconFor('folderOpen')} disabled={disabled} loading={busy}
        onClick={() => void start()}>{t('pages.literature.import_folder')}</Button>
      <Modal open={open} title={t('pages.literature.import_folder')} width={520} escapeCloses={!busy}
        onClose={() => { if (!busy) setOpen(false) }}
        footer={!busy && <Button variant="primary" onClick={() => setOpen(false)}>{t('pages.literature.btn_close')}</Button>}>
        <div className={styles.stack}>
          {failure ? <Banner tone="danger">{failure}</Banner> : busy ? (
            <>
              <ProgressBar label={t('pages.literature.import_progress')} value={report?.progress ?? 0} />
              <span className={styles.subtle}>{report?.warnings?.[0] ?? t('pages.literature.scan_folder')}</span>
            </>
          ) : report && (
            <>
              <Banner tone={report.failed ? 'warning' : 'success'}
                title={t('pages.literature.folder_count', { count: report.folderCount ?? 0 })}>
                {t('pages.literature.result_counts', { imported: report.imported, linked: report.reused,
                  skipped: report.skipped, failed: report.failed })}
              </Banner>
              {report.failed > 0 && (
                <ul className={styles.outcomeList}>
                  {report.outcomes.filter((row) => row.status === 'failed').map((row) =>
                    <li key={row.key} className={styles.failedFile}>{row.key} — {row.error}</li>
                  )}
                </ul>
              )}
            </>
          )}
        </div>
      </Modal>
    </>
  )
}
