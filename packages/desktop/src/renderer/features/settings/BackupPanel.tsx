import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import type { BackupPoint, BackupRemote } from '@researchos/shared'
import { Banner, Button, Card } from '../../design/components'
import { useT } from '../../i18n'
import { formatBytes } from '../../lib/bytes'
import { ipc } from '../../lib/ipc'
import styles from './Backup.module.css'

const defaults: BackupRemote = { bucket: '', prefix: 'researchos', region: 'us-east-1', profile: 'default', endpoint: '' }

function generate(): string {
  return Array.from(crypto.getRandomValues(new Uint8Array(32)), b => b.toString(16).padStart(2, '0')).join('')
}

export function BackupPanel({ onRestore }: { onRestore?: (root: string) => void }) {
  const t = useT()
  const [open, setOpen] = useState(false)
  const [remote, setRemote] = useState(defaults)
  const [recovery, setRecovery] = useState('')
  const [repeated, setRepeated] = useState('')
  const [generated, setGenerated] = useState(false)
  const [busy, setBusy] = useState(false)
  const [notice, setNotice] = useState('')
  const [error, setError] = useState('')
  const [days, setDays] = useState(0)
  const [items, setItems] = useState<BackupPoint[]>([])
  const [restore, setRestore] = useState<{ id: string; target: string }>()
  const status = useQuery({
    queryKey: ['backup', 'status'],
    queryFn: () => ipc.invoke('backup.status', undefined),
    enabled: open,
    refetchInterval: open ? (busy ? 600 : 4000) : false
  })
  const running = busy || !!status.data?.running
  const valid = /^[a-f0-9]{64}$/i.test(recovery) && !!remote.bucket && !!remote.prefix && !!remote.region && !!remote.profile
  const reset = () => { setItems([]); setNotice(''); setError(''); setRestore(undefined) }
  const run = async (action: () => Promise<void>) => {
    setBusy(true)
    setNotice('')
    setError('')
    try { await action() }
    catch (cause) {
      const text = cause instanceof Error ? cause.message : ''
      setError(t('backup.failure') + (text ? ' · ' + text : ''))
    } finally { setBusy(false); void status.refetch() }
  }
  const request = { remote, recovery }
  return <Card>
    <details onToggle={event => {
      const next = event.currentTarget.open
      setOpen(next)
      if (!next && !running) { setRecovery(''); setRepeated(''); setGenerated(false); reset() }
    }}>
      <summary className={styles.title}>{t(onRestore ? 'backup.from' : 'backup.title')}</summary>
      <div className={styles.form}>
        <p>{t('backup.scope')}</p>
        <fieldset className={styles.fields} disabled={running}>
          {(Object.keys(defaults) as (keyof BackupRemote)[]).map(key => <label key={key}>
            {t('backup.' + key)}
            <input value={remote[key]} spellCheck={false} autoComplete="off" onChange={e => {
              setRemote({ ...remote, [key]: e.target.value.trim() })
              reset()
            }}/>
          </label>)}
        </fieldset>
        <p>{t('backup.warning')}</p>
        <label>{t('backup.key')}
          <input type={generated ? 'text' : 'password'} readOnly={generated} disabled={running}
            autoComplete="new-password" spellCheck={false} value={recovery} onClick={e => e.currentTarget.select()}
            onChange={e => { setRecovery(e.target.value.trim()); setRepeated(''); reset() }}/>
        </label>
        {!onRestore && <>
          <div className={styles.actions}>
            <Button variant="secondary" size="sm" disabled={running} onClick={() => {
              setRecovery(generated ? '' : generate()); setGenerated(!generated); setRepeated(''); reset()
            }}>{t(generated ? 'backup.existing' : 'backup.generate')}</Button>
          </div>
          <label>{t('backup.confirm')}
            <input type="password" value={repeated} autoComplete="new-password" disabled={running}
              onChange={e => setRepeated(e.target.value.trim())}/>
          </label>
          <label>{t('backup.schedule')}
            <select disabled={running} value={days} onChange={e => setDays(Number(e.target.value))}>
              {[0, 1, 7].map(n => <option key={n} value={n}>{t('backup.days' + n)}</option>)}
            </select>
          </label>
          {days > 0 && <p>{t('backup.remember')}</p>}
          {!!status.data?.days && <div className={styles.actions}>
            <span>{t('backup.days' + status.data.days)} · {status.data.last && new Date(status.data.last).toLocaleString()}</span>
            <Button variant="secondary" size="sm" disabled={running} onClick={() => void run(async () => {
              await ipc.invoke('backup.disable', undefined)
            })}>{t('backup.stop')}</Button>
          </div>}
          {status.data?.failed && <Banner tone="danger">{t('backup.failedSchedule')}</Banner>}
        </>}
        <div className={styles.actions}>
          {!onRestore && <Button disabled={!valid || running || repeated !== recovery} onClick={() => void run(async () => {
            const point = await ipc.invoke('backup.save', { ...request, ...(days ? { days } : {}) })
            setItems([point, ...items])
            setNotice(t('backup.saved') + ' · ' + formatBytes(point.bytes, t))
            setRepeated(''); setGenerated(false)
          })}>{t('backup.save')}</Button>}
          <Button variant="secondary" disabled={!valid || running} onClick={() => void run(async () => {
            setItems([]); setRestore(undefined)
            const result = await ipc.invoke('backup.list', request)
            setItems(result)
            if (!result.length) setNotice(t('backup.empty'))
          })}>{t('backup.list')}</Button>
          {running && <Button variant="secondary" onClick={() => void ipc.invoke('backup.cancel', undefined)}>{t('backup.cancel')}</Button>}
        </div>
        {running && <progress max={status.data?.total || 1} value={status.data?.total ? status.data.done : undefined}/>}
        {error && <Banner tone="danger">{error}</Banner>}
        {notice && <Banner tone="info">{notice}</Banner>}
        {items.length > 0 && <p>{t('backup.target')}</p>}
        {items.map((item, i) => <div className={styles.entry} key={item.id}>
          <span>{new Date(item.created).toLocaleString()} · {formatBytes(item.bytes, t)} · v{item.appVersion} · {item.workspace.slice(0,8)}</span>
          {i > 0 && Date.parse(item.created) < Date.now() - 30 * 86400000 &&
            items.slice(0,i).some(p => p.workspace === item.workspace && p.compatible) && <span>{t('backup.old')}</span>}
          <Button size="sm" variant="secondary" disabled={!item.compatible || running} onClick={() => void run(async () => {
            const selected = await ipc.invoke('app.pickFolder', { title: t('backup.select') })
            if (!selected.canceled && selected.paths[0]) setRestore({ id: item.id, target: selected.paths[0] })
          })}>{t(item.compatible ? 'backup.select' : 'backup.newer')}</Button>
          {restore?.id === item.id && <>
            <span>{restore.target}</span>
            <Button disabled={running} onClick={() => void run(async () => {
              const result = await ipc.invoke('backup.restore', { ...request, ...restore })
              setNotice(t('backup.restored') + ' · ' + result.root)
              setRestore(undefined)
              onRestore?.(result.root)
            })}>{t('backup.restore')}</Button>
          </>}
        </div>)}
      </div>
    </details>
  </Card>
}
