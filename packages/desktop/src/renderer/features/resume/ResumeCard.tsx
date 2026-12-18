import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { useNavigate } from 'react-router-dom'
import { Bot, Copy, Files, History, Play } from 'lucide-react'

import { Banner, Button, Card, IconButton, Modal } from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { queryKeys } from '../../lib/query'
import { researchPositions, useWorkspaceRoot } from '../../lib/work-resume'
import { pushToast } from '../../state/toasts'
import { truncateRunes } from '../overview/format'
import { changeText, elapsed, resumeModel } from './model'
import styles from './resume.module.css'

interface Props {
  projectId: string
  name: string
  focus: string
}

export function ResumeCard({ projectId, name, focus }: Props): JSX.Element | null {
  const t = useT()
  const navigate = useNavigate()
  const root = useWorkspaceRoot()
  const [related, setRelated] = useState(false)
  const [dialog, setDialog] = useState<'history' | 'handoff' | null>(null)
  const [copyFailed, setCopyFailed] = useState(false)
  const query = useQuery({
    queryKey: [...queryKeys.project(projectId).all, 'resume', root],
    queryFn: () => ipc.invoke('project.resume', { projectId, positions: researchPositions(root!, projectId) }),
    enabled: !!root,
    staleTime: 0
  })
  if (query.isError && !query.data) {
    return <Banner tone="warning" title={t('resume.loadError')}>
      <Button size="sm" variant="ghost" onClick={() => void query.refetch()}>{t('shell.overview.error_retry')}</Button>
    </Banner>
  }
  const data = query.data
  if (!data?.lastAt) return null
  const { current, materials, sections, brief, history } = resumeModel(t, data, projectId, name, focus)
  const close = () => {
    setDialog(null)
    setCopyFailed(false)
  }
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(brief)
      close()
      pushToast({ tone: 'success', title: t('resume.copied') })
    } catch {
      setCopyFailed(true)
    }
  }

  return (
    <Card title={t('resume.title')} collapsible actions={
      <>
        <time className={styles.time} dateTime={data.lastAt} title={new Date(data.lastAt).toLocaleString()}>
          {elapsed(t, data.lastAt)}
        </time>
        {data.sessions.length > 0 && (
          <IconButton size="sm" icon={History} label={t('resume.history')} onClick={() => setDialog('history')} />
        )}
      </>
    }>
      <div className={styles.grid}>
        {sections.map(({ title, rows }) => (
          <section key={title} className={styles.group}>
            <h3>{title}</h3>
            <ul>
              {rows.slice(0, 3).map(({ text, href }, index) => (
                <li key={index} title={text}>
                  {href ? (
                    <button type="button" className={styles.link} onClick={() => navigate(href)}>
                      {truncateRunes(text, 90)}
                    </button>
                  ) : truncateRunes(text, 120)}
                </li>
              ))}
            </ul>
          </section>
        ))}
      </div>
      <div className={styles.actions}>
        {current?.href && (
          <Button variant="primary" size="sm" icon={Play} title={current.text} onClick={() => navigate(current.href!)}>
            {t('resume.restore')}
          </Button>
        )}
        {materials.length > 0 && (
          <Button size="sm" icon={Files} aria-expanded={related} onClick={() => setRelated(!related)}>
            {t('resume.related')}
          </Button>
        )}
        <Button variant="ghost" size="sm" icon={Bot} onClick={() => setDialog('handoff')}>
          {t('resume.handoff')}
        </Button>
      </div>
      {related && (
        <div className={styles.materials}>
          {materials.map(({ text, href }) => (
            <button key={href} type="button" title={text} onClick={() => href && navigate(href)}>{text}</button>
          ))}
        </div>
      )}
      <Modal open={dialog === 'handoff'} title={t('resume.handoff')} onClose={close} width={560}
        footer={<>
          <Button onClick={close}>{t('common.close')}</Button>
          <Button icon={Copy} variant="primary" onClick={() => void copy()}>{t('resume.copy')}</Button>
        </>}
      >
        <pre className={styles.brief}>{brief}</pre>
        {copyFailed && <Banner tone="warning">{t('resume.failed')}</Banner>}
      </Modal>
      <Modal open={dialog === 'history'} title={t('resume.history')} onClose={close}
        footer={<Button onClick={close}>{t('common.close')}</Button>}
      >
        {history.map((session, index) => (
          <section key={index} className={styles.record}>
            <time dateTime={session.endedAt}>{new Date(session.endedAt).toLocaleString()}</time>
            {session.reminder && <strong>{session.reminder}</strong>}
            {session.target?.href && (
              <button type="button" className={styles.link} onClick={() => navigate(session.target!.href!)}>
                {session.target.text}
              </button>
            )}
            {session.progress.map((change, i) => <div key={i}>{changeText(change)}</div>)}
          </section>
        ))}
      </Modal>
    </Card>
  )
}
