import { useState } from 'react'
import { ExternalLink, Pencil } from 'lucide-react'
import type { MinerUMode, ReadingCheck } from '@researchos/shared'
import { Badge, Banner, Button, IconButton } from '../../design/components'
import { hasBridge, ipc } from '../../lib/ipc'
import { pushToast } from '../../state/toasts'
import { useConfiguration, useLocalDay } from './mineru-token'
import { useT, type Translations } from '../../i18n'
import styles from './attachments.module.css'

export { useConfiguration } from './mineru-token'

export function Credentials() {
  const t = useT()
  const config = useConfiguration()
  const today = useLocalDay()
  const schedule = config.data?.schedule
  const due = schedule && schedule.expiry <= today
  const status = !due ? 'pages.pdf.configured' : schedule.source === 'estimate'
    ? 'pages.pdf.token_due' : schedule.expiry === today ? 'pages.pdf.token_today' : 'pages.pdf.token_expired'
  const [editing, setEditing] = useState<string | null>(null)
  const [token, setToken] = useState('')
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  async function save(value: string | null) {
    setBusy(true)
    setError('')
    try {
      await config.saveToken(value)
      setEditing(null)
      setToken('')
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally { setBusy(false) }
  }
  return <div className={styles.list}>
    <div className={styles.tokenHeader}>
      <span>{t('pages.pdf.token')}</span>
      {schedule && <>
        <Badge tone={!due ? 'neutral' : status === 'pages.pdf.token_expired' ? 'danger' : 'warning'}>
          {t(status)}
        </Badge>
        {editing === null ? <span className={styles.tokenDate}>
          <time dateTime={schedule.expiry}>
            {t(schedule.source === 'estimate' ? 'pages.pdf.token_estimate' : 'pages.pdf.token_expiry', {date:schedule.expiry})}
          </time>
          {schedule.source !== 'token' && <IconButton icon={Pencil} size="sm"
            label={t('pages.pdf.token_edit_date')} disabled={busy} onClick={() => setEditing(schedule.expiry)} />}
        </span> : <span className={styles.tokenDate}>
          <input type="date" value={editing} aria-label={t('pages.pdf.token_edit_date')}
            onChange={event => setEditing(event.target.value)} />
          <Button size="sm" disabled={!editing || busy} onClick={() => {
            config.setExpiry(editing)
            setEditing(null)
          }}>{t('common.save')}</Button>
          <Button size="sm" variant="ghost" onClick={() => setEditing(null)}>{t('common.cancel')}</Button>
        </span>}
      </>}
      <a className={styles.tokenLink} href="https://mineru.net/apiManage/token" target="_blank" rel="noopener noreferrer"
        onClick={event => {
          if (!hasBridge()) return
          event.preventDefault()
          void ipc.invoke('app.openMinerUTokens').catch(() => pushToast({
            tone: 'error', title: t('pages.pdf.token_open_failed'), message: 'https://mineru.net/apiManage/token'
          }))
        }}>
        {t('pages.pdf.token_manage')} <ExternalLink size={14} aria-hidden="true" />
      </a>
    </div>
    <div className={styles.line}>
      <input type="password" aria-label={t('pages.pdf.token')} autoComplete="new-password" maxLength={8192}
        disabled={busy} value={token} onChange={e => setToken(e.target.value)} />
    </div>
    <div className={styles.tools}>
      <Button size="sm" disabled={busy || !config.data || !token.trim()} onClick={() => void save(token.trim())}>{t('pages.pdf.save_token')}</Button>
      {config.data?.configured && <Button size="sm" variant="ghost" disabled={busy}
        onClick={() => void save(null)}>{t('pages.pdf.delete_token')}</Button>}
    </div>
    {(error || config.error) && <Banner tone="danger">{error || config.error?.message}</Banner>}
  </div>
}

export function MinerUModes({ mode, onChange }: {
  mode: MinerUMode
  onChange: (mode: MinerUMode) => void
}) {
  const t = useT()
  return <div className={styles.modes} role="radiogroup" aria-label={t('pages.pdf.miner_mode')}>
    {(['lite','precision'] as const).map(key => (
      <label key={key} data-selected={mode === key}>
        <input type="radio" checked={mode === key} value={key} name="mineru-mode" onChange={() => onChange(key)} />
        <span>
          <strong>{t('pages.pdf.miner_' + key)}</strong>
          <span className={styles.size}>{t('pages.pdf.miner_' + key + '_limits')}</span>
        </span>
      </label>
    ))}
  </div>
}

export function fileInfo(t: Translations, row: ReadingCheck) {
  const size = row.size && t('pages.pdf.miner_mb',{size:(row.size / 1048576).toFixed(2)})
  const pages = row.pages && t('pages.pdf.miner_page_count',{pages:row.pages})
  return [size,pages].filter(Boolean).join(' · ')
}

export function jobError(t: Translations, message?: string) {
  switch (message) {
    case 'Translation failed (network)': return t('pages.pdf.translate_network')
    case 'Translation failed (billing)': return t('pages.pdf.translate_billing')
    case 'Translation failed (auth)': return t('pages.pdf.translate_auth')
    case 'Translation failed (rate_limited)': return t('pages.pdf.translate_rate_limited')
    case 'Translation failed (invalid_request)': return t('pages.pdf.translate_invalid_request')
    case 'Translation failed (model_not_found)': return t('pages.pdf.translate_model_not_found')
    case 'Translation failed (server_error)': return t('pages.pdf.translate_server_error')
    case 'Translation failed': return t('pages.pdf.translate_failed')
    case 'MinerU error -30001': case 'MinerU error -60005': return t('pages.pdf.miner_size')
    case 'MinerU error -30003': case 'MinerU error -60006': return t('pages.pdf.miner_pages')
    case 'MinerU error A0202': case 'MinerU error A0211': case 'MinerU HTTP 401':
    case 'MinerU HTTP 403': case 'MinerU token missing': return t('pages.pdf.miner_bad_token')
    case 'MinerU HTTP 429': return t('pages.pdf.miner_rate')
    case 'MinerU parsing failed': case 'Parsing failed': return t('pages.pdf.miner_failed')
    default: return message || t('pages.pdf.miner_failed')
  }
}
