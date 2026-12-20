import { useEffect, useRef, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from 'react-router-dom'
import type { CommandMap } from '@researchos/shared'
import { useT } from '../../i18n'
import { ipc } from '../../lib/ipc'
import { readStorage, writeStorage } from '../../lib/storage'
import { useWorkspaceRoot } from '../../lib/work-resume'
import { pushToast } from '../../state/toasts'
import { addDays, isCalendarDate } from '../weekly/weekly-format'

type Config = CommandMap['literature.reading.configure']['res']
type Schedule = { start: string; expiry: string; source: 'token' | 'estimate' | 'manual' }
const INTERVAL = 90

function localDay(now = new Date()) {
  return [now.getFullYear(), String(now.getMonth() + 1).padStart(2, '0'), String(now.getDate()).padStart(2, '0')].join('-')
}

export function useLocalDay() {
  const [today, setToday] = useState(localDay)
  useEffect(() => {
    let timer: number
    const check = () => {
      window.clearTimeout(timer)
      const now = new Date()
      setToday(localDay(now))
      const midnight = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1)
      timer = window.setTimeout(check, midnight.getTime() - now.getTime())
    }
    check()
    window.addEventListener('focus', check)
    document.addEventListener('visibilitychange', check)
    return () => {
      window.clearTimeout(timer)
      window.removeEventListener('focus', check)
      document.removeEventListener('visibilitychange', check)
    }
  }, [])
  return today
}

// Only calendar dates are persisted here. Credentials stay in the OS keyring.
function withSchedule(config: Config, key: string, reset = false) {
  const stored = reset ? null : readStorage(key)
  const [saved, manual] = stored?.split('|') ?? []
  const today = localDay()
  const start = saved && isCalendarDate(saved) ? saved : today
  const issued = config.issuedOn && isCalendarDate(config.issuedOn) ? config.issuedOn : start
  let schedule: Schedule | null = null
  if (config.configured) {
    if (config.expiresOn && isCalendarDate(config.expiresOn)) {
      schedule = { start, expiry: config.expiresOn, source: 'token' }
    } else if (manual && isCalendarDate(manual)) {
      schedule = { start, expiry: manual, source: 'manual' }
    } else {
      schedule = { start, expiry: addDays(issued, INTERVAL), source: 'estimate' }
    }
  }
  const next = schedule ? start + '|' + (schedule.source === 'manual' ? schedule.expiry : '') : ''
  if ((stored ?? '') !== next || reset) writeStorage(key, next)
  if (reset) writeStorage(key + '.notice', '')
  return { ...config, schedule }
}

export function useConfiguration(enabled = true) {
  const root = useWorkspaceRoot()
  const client = useQueryClient()
  const queryKey = ['literature', 'mineru', 'configuration', root]
  const key = 'researchos.mineru.dates:' + root
  const query = useQuery({
    queryKey, enabled: enabled && !!root, retry: false, staleTime: 0,
    queryFn: async () => withSchedule(await ipc.invoke('literature.reading.configure', {}), key)
  })
  async function saveToken(token: string | null) {
    const config = await ipc.invoke('literature.reading.configure', { token })
    await client.cancelQueries({ queryKey })
    client.setQueryData(queryKey, withSchedule(config, key, true))
  }
  function setExpiry(day: string) {
    if (!query.data?.schedule || query.data.expiresOn || !isCalendarDate(day)) return
    writeStorage(key, query.data.schedule.start + '|' + day)
    client.setQueryData(queryKey, withSchedule(query.data, key))
  }
  return { data: query.data, error: query.error, saveToken, setExpiry, noticeKey: key + '.notice' }
}

// Catch up after the app has been closed without replaying every missed cycle.
export function reminderDate({ start, expiry }: Schedule, today: string) {
  const first = addDays(start, INTERVAL)
  const anchor = today >= expiry ? expiry : first
  if (today < anchor) return null
  const elapsed = (Date.parse(today) - Date.parse(anchor)) / 86400000
  return addDays(anchor, Math.floor(elapsed / INTERVAL) * INTERVAL)
}

export function MinerUTokenReminder() {
  const t = useT()
  const navigate = useNavigate()
  const today = useLocalDay()
  const { data, noticeKey } = useConfiguration()
  const schedule = data?.schedule
  const shown = useRef('')
  useEffect(() => {
    if (!schedule) {
      shown.current = ''
      return
    }
    const due = reminderDate(schedule, today)
    if (!due || shown.current === due || readStorage(noticeKey) === due) return
    shown.current = due
    writeStorage(noticeKey, due)
    pushToast({
      tone: 'warning',
      title: t('pages.pdf.token_renew'),
      message: t(schedule.source === 'estimate' ? 'pages.pdf.token_estimate' : 'pages.pdf.token_expiry', { date: schedule.expiry }),
      action: { label: t('pages.pdf.token_update'), onClick: () => navigate('/settings?tab=external') }
    })
  }, [schedule, today, noticeKey, navigate, t])
  return null
}
