import { useEffect, useRef, useState } from 'react'
import { useLocation } from 'react-router-dom'
import { useQueryClient } from '@tanstack/react-query'
import { BookmarkCheck } from 'lucide-react'

import type { Project } from '@researchos/shared'
import { Banner, Button, Modal, TextInput } from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { flushEditors, queryKeys } from '../../lib/query'
import { rememberPosition, researchPositions } from '../../lib/work-resume'
import { resolveRoute } from '../../routes'
import { pushToast } from '../../state/toasts'
import styles from './resume.module.css'

export function EndSession({ project, root }: { project: Project; root: string }): JSX.Element | null {
  const t = useT()
  const { pathname, search } = useLocation()
  const client = useQueryClient()
  const [open, setOpen] = useState(false)
  const [reminder, setReminder] = useState('')
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState('')
  const form = useRef<HTMLFormElement>(null)
  const active = project.status === 'active'
  const projectId = project.id

  useEffect(() => {
    const route = resolveRoute(pathname)
    if (!active || !route || route.params.projectId !== projectId || !route.params.entityId) return
    const kind = route.entry.kind
    if (kind !== 'note' && kind !== 'idea' && kind !== 'experiment' && kind !== 'run' && kind !== 'task') return
    const tab = new URLSearchParams(search).get('view')
    const view = tab && /^[a-z_]{1,32}$/.test(tab) ? tab : undefined
    rememberPosition(root, projectId, { kind, entityId: route.params.entityId, view })
  }, [root, active, projectId, pathname, search])

  useEffect(() => {
    if (!active) return
    if (open) {
      form.current?.querySelector('input')?.focus()
      return
    }
    const shortcut = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || event.repeat || event.altKey ||
        !(event.ctrlKey || event.metaKey) || !event.shiftKey || event.key.toLowerCase() !== 'e' ||
        document.querySelector('[aria-modal="true"]')) return
      event.preventDefault()
      setOpen(true)
    }
    window.addEventListener('keydown', shortcut)
    return () => window.removeEventListener('keydown', shortcut)
  }, [active, open])

  if (!active) return null
  const close = () => {
    if (saving) return
    setOpen(false)
    setError('')
  }
  const save = async () => {
    if (saving) return
    setSaving(true)
    setError('')
    try {
      await flushEditors('end-session')
      await ipc.invoke('project.endSession', {
        projectId, reminder: reminder.trim(), positions: researchPositions(root, projectId)
      })
      void client.invalidateQueries({ queryKey: [...queryKeys.project(projectId).all, 'resume', root] })
      setOpen(false)
      setReminder('')
      pushToast({ tone: 'success', title: t('resume.saved') })
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setSaving(false)
    }
  }

  return (
    <>
      <Button
        size="sm" icon={BookmarkCheck} className={styles.end} onClick={() => setOpen(true)}
        aria-label={t('resume.end')} aria-keyshortcuts="Control+Shift+E Meta+Shift+E"
        title={t('resume.end') + ' · Ctrl/⌘ + Shift + E'}
      >
        {t('resume.end')}
      </Button>
      <Modal open={open} title={t('resume.end') + ' · ' + project.name} onClose={close} width={460}
        footer={<>
          <Button onClick={close} disabled={saving}>{t('common.cancel')}</Button>
          <Button variant="primary" disabled={saving} onClick={() => void save()}>{t('resume.save')}</Button>
        </>}
      >
        <form ref={form} onSubmit={(event) => { event.preventDefault(); void save() }}>
          <TextInput label={t('resume.reminder')} value={reminder} onChange={setReminder}
            maxLength={500} placeholder={t('resume.placeholder')} disabled={saving} />
          {error && <Banner tone="danger">{error}</Banner>}
        </form>
      </Modal>
    </>
  )
}
