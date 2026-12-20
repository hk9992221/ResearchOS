import { pushToast } from '../../state/toasts'
import { useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'

import type { EvidenceDirection, EvidenceResultSelection, EvidenceView, IdeaDetail } from '@researchos/shared'

import { Button, Modal, SelectField } from '../../design/components'
import { useT } from '../../i18n'
import { queryKeys } from '../../lib/query'
import { ideasApi } from './api'
import { SourcePicker, type SourceRefValue } from './SourcePicker'
import styles from './ideas.module.css'

export interface EvidenceCreateDialogProps {
  readonly open: boolean
  readonly projectId: string
  readonly idea: IdeaDetail
  readonly prefill?: { runId: string; result?: EvidenceResultSelection }
  readonly onClose: () => void
  readonly onCreated: (evidence: EvidenceView) => void
}

/** New evidence: direction, Markdown content and the exact source row. */
export function EvidenceCreateDialog({
  open,
  projectId,
  idea,
  prefill,
  onClose,
  onCreated
}: EvidenceCreateDialogProps): JSX.Element {
  const t = useT()
  const queryClient = useQueryClient()
  const [direction, setDirection] = useState<EvidenceDirection | 'pending'>(prefill ? 'pending' : 'support')
  const [condition, setCondition] = useState('')
  const [manualComparison, setManualComparison] = useState(false)
  const [comparisonRun, setComparisonRun] = useState<SourceRefValue | null>(null)
  const [basis, setBasis] = useState('')
  const [sourceValid, setSourceValid] = useState(false)
  const [content, setContent] = useState(prefill?.result?.metricKey ? `${prefill.result.metricKey}: ${prefill.result.value ?? ''} ${prefill.result.unit ?? ''}`.trim() : '')
  const [source, setSource] = useState<SourceRefValue | null>(prefill ? {type: 'run', id: prefill.runId} : null)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  const close = (): void => {
    if (busy) return
    setContent('')
    setSource(null)
    setError(null)
    onClose()
  }

  const submit = async (): Promise<void> => {
    if (content.trim() === '') {
      setError(t('pages.ideas.evidence_content_required'))
      return
    }
    if (source === null || !sourceValid) {
      setError(t('pages.ideas.source_required'))
      return
    }
    setBusy(true)
    setError(null)
    try {
      const created = await ideasApi.evidence.create({
        projectId,
        ideaId: idea.id,
        direction: direction === 'pending' ? 'support' : direction,
        pending: direction === 'pending',
        condition,
        comparison: source.type === 'run' && manualComparison && comparisonRun ? {runId: comparisonRun.id, basis} : undefined,
        result: source.type === 'run' && source.id === prefill?.runId ? prefill.result : undefined,
        content,
        source: { type: source.type, id: source.id }
      })
      await queryClient.invalidateQueries({ queryKey: queryKeys.ideas.all(projectId) })
      setContent('')
      setSource(null)
      onCreated(created)
    } catch (cause) {
      pushToast({ tone: 'error', title: cause instanceof Error ? cause.message : t('pages.ideas.toast_evidence_fail') })
    } finally {
      setBusy(false)
    }
  }

  return (
    <Modal
      open={open}
      title={t('pages.ideas.add_title')}
      onClose={close}
      footer={
        <>
          <Button variant="secondary" onClick={close} disabled={busy}>
            {t('pages.ideas.ai_cancel')}
          </Button>
          <Button variant="primary" onClick={() => void submit()} disabled={busy || !sourceValid || (manualComparison && source?.type === 'run' && (!comparisonRun || !basis.trim()))} aria-busy={busy}>
            {t('pages.ideas.add_confirm')}
          </Button>
        </>
      }
    >
      <SelectField
        label={t('pages.ideas.field_direction')}
        value={direction}
        options={[
          { value: 'support', label: t('pages.ideas.direction_support') },
          { value: 'oppose', label: t('pages.ideas.direction_oppose') },
          { value: 'pending', label: t('pages.ideas.pending_material') }
        ]}
        onChange={(next) => setDirection(next as EvidenceDirection | 'pending')}
      />
      <div className={styles.formBlock}>
        <label className={styles.fieldLabel} htmlFor="idea-evidence-content">
          {t('pages.ideas.field_evidence_content')}
          <span className={styles.muted}>{t('pages.ideas.field_evidence_hint')}</span>
        </label>
        <textarea
          id="idea-evidence-content"
          className={styles.textarea}
          rows={5}
          value={content}
          onChange={(event) => {
            setContent(event.target.value)
            setError(null)
          }}
        />
      </div>
      <label className={styles.fieldLabel}>{t('pages.ideas.condition')}<textarea className={styles.textarea} rows={2} value={condition} onChange={(event) => setCondition(event.target.value)} /></label>
      <SourcePicker projectId={projectId} value={source} onChange={setSource} onValidityChange={setSourceValid} />
      {source?.type === 'run' && <label><input type="checkbox" checked={manualComparison} onChange={(event) => setManualComparison(event.target.checked)} />{t('pages.ideas.manual_comparison')}</label>}
      {source?.type === 'run' && manualComparison && <><SourcePicker projectId={projectId} value={comparisonRun} onChange={setComparisonRun} types={['run']} label={t('pages.ideas.comparison_run')} /><label className={styles.fieldLabel}>{t('pages.ideas.comparison_basis')}<textarea className={styles.textarea} value={basis} onChange={(event) => setBasis(event.target.value)} /></label></>}
      {error !== null && (
        <p className={styles.fieldError} role="alert">
          {error}
        </p>
      )}
    </Modal>
  )
}