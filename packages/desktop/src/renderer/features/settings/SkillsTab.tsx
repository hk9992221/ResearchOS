import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Copy, Plus, RotateCcw, Trash2 } from 'lucide-react'
import ReactMarkdown from 'react-markdown'

import { WEEKLY_SKILL_LIMITS as limits, type WeeklySkill } from '@researchos/shared'
import {
  Badge, Banner, Button, Card, ConfirmDialog, ErrorState, IconButton, Modal, Skeleton, TextInput
} from '../../design/components'
import { useT } from '../../i18n'
import { pushToast } from '../../state/toasts'
import { defaultSkill } from '../weekly/SkillPicker'
import { weeklyApi, weeklyKeys } from '../weekly/weekly-api'
import styles from './SkillsTab.module.css'

interface Draft {
  id?: string
  name: string
  prompt: string
}

type Dialog =
  | { kind: 'edit'; draft: Draft }
  | { kind: 'reset' | 'delete'; skill: WeeklySkill }

type Change =
  | { kind: 'save'; draft: Draft }
  | { kind: 'reset' | 'delete' | 'select'; id: string }

function update(change: Change) {
  switch (change.kind) {
    case 'select': return weeklyApi.setDefaultSkill(change.id)
    case 'delete': return weeklyApi.deleteSkill(change.id)
    case 'reset': return weeklyApi.saveSkill({ id: 'default', reset: true })
    case 'save': return weeklyApi.saveSkill(change.draft)
  }
}

export function SkillsTab(): JSX.Element {
  const t = useT()
  const client = useQueryClient()
  const query = useQuery({ queryKey: weeklyKeys.skills, queryFn: weeklyApi.skills })
  const [dialog, setDialog] = useState<Dialog | null>(null)
  const mutation = useMutation({
    mutationFn: update,
    onSuccess: async (set, change) => {
      await client.cancelQueries({ queryKey: weeklyKeys.skills })
      client.setQueryData(weeklyKeys.skills, set)
      setDialog(null)
      if (change.kind !== 'select') {
        pushToast({
          tone: 'success',
          title: t(change.kind === 'delete' ? 'pages.weekly_review.skill_deleted' :
            change.kind === 'reset' ? 'pages.settings.skills.restored' : 'pages.weekly_review.skill_saved')
        })
      }
    }
  })

  if (query.isPending) return <Skeleton rows={4} />
  if (query.isError) {
    return (
      <ErrorState
        title={t('pages.settings.skills.load_error')}
        message={query.error.message}
        onRetry={() => void query.refetch()}
        retryLabel={t('shell.overview.error_retry')}
      />
    )
  }

  const { skills } = query.data
  const current = defaultSkill(query.data)
  const full = skills.filter(skill => skill.source === 'custom').length >= limits.count
  const busy = mutation.isPending
  const show = (next: Dialog | null) => {
    if (busy) return
    mutation.reset()
    setDialog(next)
  }
  const copy = (skill: WeeklySkill) => {
    const suffix = t('pages.settings.skills.copy_suffix')
    const copyName = (ending: string) =>
      Array.from(skill.name).slice(0, limits.name - Array.from(ending).length).join('') + ending
    let name = copyName(suffix)
    let number = 2
    while (skills.some(item => item.name === name)) name = copyName(suffix + ' ' + number++)
    show({ kind: 'edit', draft: { name, prompt: skill.prompt } })
  }
  const error = mutation.error && <Banner tone="danger">{mutation.error.message}</Banner>
  const reset = dialog?.kind === 'reset'

  return (
    <>
      <Card
        title={t('pages.settings.skills.default')}
        actions={
          <Button
            variant="primary" size="sm" icon={Plus} disabled={busy || full}
            onClick={() => show({ kind: 'edit', draft: { name: '', prompt: '' } })}
          >
            {t('pages.weekly_review.skill_new')}
          </Button>
        }
      >
        {dialog === null && error}
        <div role="radiogroup" aria-label={t('pages.settings.skills.default')}>
          {skills.map(skill => (
            <div key={skill.id} className={styles.skill}>
              <label className={styles.choice}>
                <input
                  type="radio"
                  name="weekly-skill"
                  value={skill.id}
                  checked={skill.id === current?.id}
                  disabled={busy}
                  onChange={() => mutation.mutate({ kind: 'select', id: skill.id })}
                />
                <span>{skill.name}</span>
                {skill.source === 'builtin' && (
                  <Badge>{t(skill.customized ? 'pages.settings.skills.modified' : 'pages.weekly_review.skill_builtin')}</Badge>
                )}
                {skill.source === 'plugin' && <Badge>{t('pages.settings.skills.plugin')}</Badge>}
              </label>
              <div className={styles.actions} role="group" aria-label={skill.name}>
                {skill.source !== 'plugin' && (
                  <Button
                    variant="ghost" size="sm" disabled={busy}
                    onClick={() => show({ kind: 'edit', draft: { id: skill.id, name: skill.name, prompt: skill.prompt } })}
                  >
                    {t('pages.weekly_review.skill_edit')}
                  </Button>
                )}
                <IconButton
                  size="sm" icon={Copy} label={t('pages.weekly_review.skill_copy')}
                  disabled={busy || full} onClick={() => copy(skill)}
                />
                {skill.source === 'builtin' && skill.customized && (
                  <IconButton
                    size="sm" icon={RotateCcw} label={t('pages.settings.skills.reset')}
                    disabled={busy} onClick={() => show({ kind: 'reset', skill })}
                  />
                )}
                {skill.source === 'custom' && (
                  <IconButton
                    size="sm" icon={Trash2} label={t('pages.weekly_review.skill_delete')}
                    disabled={busy} onClick={() => show({ kind: 'delete', skill })}
                  />
                )}
              </div>
            </div>
          ))}
        </div>
        {full && <Banner tone="info">{t('pages.settings.skills.limit', { count: limits.count })}</Banner>}
      </Card>

      {current && (
        <Card title={t('pages.weekly_review.skill_prompt')}>
          <div key={current.id} className={styles.preview} tabIndex={0} aria-label={current.name} role="region">
            <ReactMarkdown skipHtml disallowedElements={['img', 'a']} unwrapDisallowed>
              {current.prompt}
            </ReactMarkdown>
          </div>
        </Card>
      )}

      {dialog?.kind === 'edit' && (
        <SkillEditor
          initial={dialog.draft}
          busy={busy}
          error={mutation.error}
          onCancel={() => show(null)}
          onSave={draft => mutation.mutate({ kind: 'save', draft })}
        />
      )}
      {dialog && dialog.kind !== 'edit' && (
        <ConfirmDialog
          open
          busy={busy}
          tone="danger"
          title={t(reset ? 'pages.settings.skills.reset' : 'pages.weekly_review.skill_delete')}
          description={t(reset ? 'pages.settings.skills.reset_message'
            : dialog.skill.id === current?.id ? 'pages.settings.skills.delete_default'
            : 'pages.settings.skills.delete_message', { name: dialog.skill.name })}
          confirmLabel={t(reset ? 'pages.settings.skills.reset' : 'pages.settings.ai.btn_delete')}
          cancelLabel={t('common.cancel')}
          onCancel={() => show(null)}
          onConfirm={() => mutation.mutate({ kind: dialog.kind, id: dialog.skill.id })}
        >
          {error}
        </ConfirmDialog>
      )}
    </>
  )
}

function SkillEditor({ initial, busy, error, onCancel, onSave }: {
  initial: Draft
  busy: boolean
  error: Error | null
  onCancel: () => void
  onSave: (draft: Draft) => void
}): JSX.Element {
  const t = useT()
  const [name, setName] = useState(initial.name)
  const [prompt, setPrompt] = useState(initial.prompt)
  const [discard, setDiscard] = useState(false)
  const changed = name !== initial.name || prompt !== initial.prompt
  const bytes = new TextEncoder().encode(prompt.trim()).length
  const overflow = bytes > limits.promptBytes
  const longName = Array.from(name.trim()).length > limits.name
  const valid = !longName && !overflow && bytes > 0 && name.trim() !== ''
  const close = () => {
    if (busy) return
    if (changed) setDiscard(true)
    else onCancel()
  }

  if (discard) {
    return (
      <ConfirmDialog
        open
        tone="danger"
        title={t('pages.settings.skills.discard_title')}
        confirmLabel={t('pages.settings.skills.discard')}
        cancelLabel={t('pages.settings.skills.keep_editing')}
        onCancel={() => setDiscard(false)}
        onConfirm={onCancel}
      />
    )
  }
  return (
    <Modal
      open
      width={760}
      title={t(initial.id ? 'pages.weekly_review.skill_edit_title' : 'pages.weekly_review.skill_new_title')}
      onClose={close}
      footer={
        <>
          <Button disabled={busy} onClick={close}>{t('common.cancel')}</Button>
          <Button
            variant="primary" disabled={busy || !valid || (!!initial.id && !changed)}
            onClick={() => onSave({ ...initial, name: name.trim(), prompt: prompt.trim() })}
          >
            {t('common.save')}
          </Button>
        </>
      }
    >
      <div className={styles.editor}>
        <TextInput
          label={t('pages.weekly_review.skill_name')}
          value={name}
          disabled={busy}
          placeholder={t('pages.weekly_review.skill_name_hint')}
          error={longName ? t('pages.settings.skills.long_name', { count: limits.name }) : undefined}
          onChange={setName}
        />
        <label className={styles.instructions}>
          <span>{t('pages.weekly_review.skill_prompt')}</span>
          <textarea
            value={prompt}
            disabled={busy}
            aria-invalid={overflow}
            aria-describedby="skill-bytes"
            placeholder={t('pages.settings.skills.prompt_hint')}
            onChange={event => setPrompt(event.target.value)}
          />
        </label>
        <div className={styles.summary}>
          <span>{t('pages.settings.skills.rules')}</span>
          <span id="skill-bytes" className={overflow ? styles.error : undefined}>
            {t('pages.settings.skills.bytes', { bytes, max: limits.promptBytes })}
          </span>
        </div>
        {error && <Banner tone="danger">{error.message}</Banner>}
      </div>
    </Modal>
  )
}
