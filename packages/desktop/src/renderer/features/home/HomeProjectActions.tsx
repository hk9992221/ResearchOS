import { Banner } from '../../design/components'
import { useEffect, useRef, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { ArrowDown, ArrowUp, ListFilter, Pin, PinOff, SquarePen } from 'lucide-react'
import type { DashboardSnapshot } from '@researchos/shared'
import { Button, IconButton, Menu, Modal, SelectField, TextInput } from '../../design/components'
import { ipc } from '../../lib/ipc'
import { useT } from '../../i18n'
import { readStorage, writeStorage } from '../../lib/storage'
import styles from './home.module.css'

function readPins(key: string): string[] {
  try {
    const value: unknown = JSON.parse(readStorage(key) ?? '[]')
    return Array.isArray(value) ? [...new Set(value.filter(item => typeof item === 'string'))] : []
  } catch { return [] }
}

export function usePinnedProjects(snapshot: DashboardSnapshot | undefined) {
  const key = 'researchos.home.pinned:' + (snapshot?.workspace?.root ?? '')
  const [stored, setStored] = useState(() => ({ key, ids: readPins(key) }))
  const cards = snapshot?.projects ?? []
  const active = new Set(cards.filter(card => !card.archived).map(card => card.project.id))
  const ids = (stored.key === key ? stored.ids : readPins(key)).filter(id => active.has(id))
  const update = (next: string[]) => {
    setStored({ key, ids: next })
    writeStorage(key, JSON.stringify(next))
  }
  useEffect(() => {
    if (!snapshot) return
    if (stored.key !== key) setStored({ key, ids: readPins(key) })
    else if (ids.length !== stored.ids.length) update(ids)
  }, [snapshot, key, stored.key, stored.ids.length, ids.length])

  useEffect(() => {
    const sync = (event: StorageEvent) => {
      if (event.key === key) setStored({ key, ids: readPins(key) })
    }
    window.addEventListener('storage', sync)
    return () => window.removeEventListener('storage', sync)
  }, [key])

  const ordered = [
    ...ids.flatMap(id => cards.filter(card => card.project.id === id)),
    ...cards.filter(card => !ids.includes(card.project.id))
  ]
  return {
    ids, ordered,
    toggle: (id: string) => update(ids.includes(id) ? ids.filter(item => item !== id) : [...ids, id]),
    move: (id: string, delta: number) => {
      const i = ids.indexOf(id), j = i + delta
      if (i < 0 || j < 0 || j >= ids.length) return
      const next = [...ids]
      ;[next[i], next[j]] = [next[j]!, next[i]!]
      update(next)
    }
  }
}

export function ProjectActions({ pins, id, name }: {
  pins: ReturnType<typeof usePinnedProjects>; id: string; name: string
}): JSX.Element {
  const t = useT()
  const index = pins.ids.indexOf(id)
  const pinned = index >= 0
  return (
    <div className={styles.projectActions} data-pinned={pinned}>
      <Menu label={t('home.actions', {name})} triggerIcon={pinned ? Pin : undefined} items={[
        { id:'pin', label:t(pinned ? 'shell.home.unpin' : 'shell.home.pin'), icon:pinned ? PinOff : Pin,
          onSelect: () => pins.toggle(id) },
        ...(pinned && pins.ids.length > 1 ? [
          { id:'up', label:t('shell.home.pin_up'), icon:ArrowUp, disabled:index===0, onSelect:()=>pins.move(id,-1) },
          { id:'down', label:t('shell.home.pin_down'), icon:ArrowDown, disabled:index===pins.ids.length-1, onSelect:()=>pins.move(id,1) }
        ] : [])
      ]} />
    </div>
  )
}

export function ProjectFilter({ days, onChange }: { days: number; onChange: (n:number) => void }) {
  const t = useT()
  const [open, setOpen] = useState(false)
  const [value,setValue] = useState('')
  const close = () => setOpen(false)
  const select = (n:number) => { onChange(n); close() }
  return <>
    <IconButton icon={ListFilter} active={days > 0} label={t('home.filter')} onClick={() => {
      setValue(days ? String(days) : '')
      setOpen(true)
    }}/>
    <Modal open={open} title={t('home.filter')} onClose={close} width={360}
      footer={<>
        <Button variant="ghost" onClick={() => select(0)}>{t('home.anyProject')}</Button>
        <Button variant="primary" form="home-filter" type="submit">{t('home.filter')}</Button>
      </>}>
      <form id="home-filter" onSubmit={e => { e.preventDefault(); select(Number(value)) }}>
        <TextInput label={t('home.inactiveLabel')} type="number" min={0} max={365} step={1} value={value} onChange={setValue}/>
      </form>
    </Modal>
  </>
}

export function QuickCapture({ snapshot }: { snapshot: DashboardSnapshot }) {
  const t = useT()
  const client = useQueryClient()
  const key = 'researchos.home.capture:' + (snapshot.workspace?.root ?? '')
  const active = snapshot.projects.filter(card => !card.archived && !card.degraded)
  const [open, setOpen] = useState(false)
  const [project, setProject] = useState('')
  const [kind, setKind] = useState('task')
  const [title, setTitle] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const lock = useRef(false)
  const available = active.some(card => card.project.id === project)
  const canSubmit = available && !busy && !!title.trim()
  const close = () => { if (!lock.current) setOpen(false) }

  async function submit(): Promise<void> {
    if (lock.current || !canSubmit) return
    lock.current = true
    setBusy(true)
    setError('')
    try {
      const input = { projectId:project, title:title.trim() }
      if (kind === 'task') await ipc.invoke('project.tasks.quickAdd', input)
      else if (kind === 'note') await ipc.invoke('project.notes.quickAdd', input)
      else await ipc.invoke('project.ideas.quickAdd', input)
      writeStorage(key, project)
      setTitle('')
      setOpen(false)
      await client.invalidateQueries({ queryKey:['projects'] })
    } catch (cause) { setError(String(cause)) }
    finally { lock.current = false; setBusy(false) }
  }
  if (!active.length && !open) return null
  return <>
    <Button icon={SquarePen} variant="ghost" onClick={() => {
      const prior = readStorage(key)
      setProject(active.find(card => card.project.id === prior)?.project.id ?? active[0]?.project.id ?? '')
      setError('')
      setOpen(true)
    }}>{t('shell.home.quick_capture')}</Button>
    <Modal open={open} title={t('shell.home.quick_capture')} onClose={close} width={460}
      footer={<>
        <Button disabled={busy} onClick={close}>{t('common.cancel')}</Button>
        <Button variant="primary" type="submit" form="home-capture" disabled={!canSubmit}>{t('common.save')}</Button>
      </>}>
      <form id="home-capture" className={styles.capture} onSubmit={event => { event.preventDefault(); void submit() }}>
        <SelectField label={t('shell.home.tasks_project')} value={project} disabled={busy}
          options={active.map(card => ({value:card.project.id, label:card.project.name}))} onChange={setProject}/>
        <SelectField label={t('shell.home.capture_type')} value={kind} disabled={busy}
          options={['task','note','idea'].map(value => ({value,label:t('shell.home.capture_' + value)}))} onChange={setKind}/>
        <TextInput label={t('shell.home.capture_title')} value={title} disabled={busy} onChange={setTitle}/>
        {!available && <Banner tone="warning">{t('shell.home.capture_unavailable')}</Banner>}
        {error && <Banner tone="danger">{error}</Banner>}
      </form>
    </Modal>
  </>
}
