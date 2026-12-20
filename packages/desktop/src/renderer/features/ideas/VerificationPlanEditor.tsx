import { Banner } from '../../design/components'
import { useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import type { IdeaDetail, VerificationPlan } from '@researchos/shared'
import { Button } from '../../design/components'
import { useT } from '../../i18n'
import { queryKeys } from '../../lib/query'
import { ideasApi } from './api'
import styles from './ideas.module.css'

export function VerificationPlanEditor({projectId, idea, archived}: {projectId: string; idea: IdeaDetail; archived: boolean}): JSX.Element {
  const t = useT()
  const client = useQueryClient()
  const [plan, setPlan] = useState<VerificationPlan>(idea.verificationPlan ?? {support:'', oppose:'', boundary:''})
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  async function save(): Promise<void> {
    setBusy(true)
    setError('')
    try {
      await ideasApi.update(projectId, idea.id, {verificationPlan: plan}, idea.updatedAt)
      await client.invalidateQueries({queryKey: queryKeys.ideas.all(projectId)})
    } catch (cause) { setError(String(cause)) }
    finally { setBusy(false) }
  }
  return <section className={styles.formBlock}>
    <h2 className={styles.subTitle}>{t('pages.ideas.plan_title')}</h2>
    {(['support','oppose','boundary'] as const).map((key) => <label key={key} className={styles.fieldLabel}>
      {t(key === 'support' ? 'pages.ideas.plan_support' : key === 'oppose' ? 'pages.ideas.plan_oppose' : 'pages.ideas.plan_boundary')}
      <textarea className={styles.textarea} value={plan[key]} rows={2} disabled={archived || busy} onChange={(event) => setPlan(prev => ({...prev,[key]: event.target.value}))}/>
    </label>)}
    <Button size="sm" disabled={archived || busy} onClick={() => void save()}>{t('pages.ideas.btn_save')}</Button>
    {error && <Banner tone="danger">{error}</Banner>}
  </section>
}