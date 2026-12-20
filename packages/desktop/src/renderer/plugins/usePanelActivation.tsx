import { useCallback, useEffect, useRef, useState } from 'react'

import { translate } from '../i18n'
import { ipc } from '../lib/ipc'
import styles from './PluginFrame.module.css'

/** The parent keys the panel by plugin and contribution so a new target starts cold. */
export function usePanelActivation(pluginId: string, panelId?: string, onError?: (error: unknown) => void) {
  const [failed, setFailed] = useState(false)
  const [ready, setReady] = useState(panelId === undefined)
  const [attempt, setAttempt] = useState(0)
  const opened = useRef(performance.now())
  const errorRef = useRef(onError)
  errorRef.current = onError

  useEffect(() => {
    if (panelId === undefined) return
    let current = true
    opened.current = performance.now()
    void ipc.invoke('plugins.activate', { pluginId, kind: 'panel', id: panelId }).then(() => {
      if (current) setReady(true)
    }).catch(error => {
      if (!current) return
      setFailed(true)
      errorRef.current?.(error)
    })
    return () => { current = false }
  }, [pluginId, panelId, attempt])

  const handleError = useCallback(
    (error: unknown) => {
      setFailed(true)
      onError?.(error)
    },
    [onError]
  )

  const retry = () => {
    setFailed(false)
    setReady(panelId === undefined)
    setAttempt(value => value + 1)
  }
  const fallback = failed ? (
    <div role="alert" className={styles.error}>
      {translate('pages.plugins.panel_failed')}{' '}
      <button type="button" onClick={retry}>{translate('pages.plugins.retry')}</button>
    </div>
  ) : null
  return { ready: ready && !failed, fallback, opened, handleError }
}
