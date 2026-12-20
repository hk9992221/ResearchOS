import { useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'

import { Banner, Button, TextInput } from '../../design/components'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import styles from './UpdatePanel.module.css'

const tokenKey = ['app', 'update', 'token']

export function UpdateToken({ busy, onSaving, onChanged }: {
  busy: boolean
  onSaving: (saving: boolean) => void
  onChanged: () => void
}): JSX.Element {
  const t = useT()
  const client = useQueryClient()
  const [draft, setDraft] = useState('')
  const [failed, setFailed] = useState(false)
  const status = useQuery({
    queryKey: tokenKey,
    queryFn: () => ipc.invoke('app.update.token.status'),
    retry: false,
    refetchOnWindowFocus: false
  })
  const configured = status.data?.configured
  const disabled = busy || status.isFetching || status.isError

  async function save(token: string | null) {
    if (disabled || token === '') return
    onSaving(true)
    setFailed(false)
    try {
      // Keep the credential out of query data and mutation history.
      const next = await ipc.invoke('app.update.token.set', { token })
      client.setQueryData(tokenKey, next)
      setDraft('')
      onChanged()
    } catch {
      setFailed(true)
    } finally {
      onSaving(false)
    }
  }

  return (
    <div className={styles.token}>
      <form className={styles.tokenForm} onSubmit={event => {
        event.preventDefault()
        void save(draft.trim())
      }}>
        <TextInput
          label={t('pages.settings.update.token')}
          type="password"
          autoComplete="new-password"
          spellCheck={false}
          value={draft}
          placeholder={t(configured ? 'pages.settings.update.replaceToken' : 'pages.settings.update.optionalToken')}
          onChange={value => { setDraft(value); setFailed(false) }}
          disabled={disabled}
        />
        {configured && (
          <>
            <span role="status" className={styles.tokenStatus}>{t('pages.settings.update.tokenSaved')}</span>
            <Button variant="ghost" disabled={disabled} onClick={() => void save(null)}>
              {t('pages.settings.update.removeToken')}
            </Button>
          </>
        )}
        <Button type="submit" disabled={disabled || !draft.trim()}>{t('common.save')}</Button>
      </form>
      {status.isError && <Banner tone="warning">{t('pages.settings.update.noKeyring')}</Banner>}
      {failed && <Banner tone="danger">{t('pages.settings.update.tokenFailed')}</Banner>}
    </div>
  )
}
