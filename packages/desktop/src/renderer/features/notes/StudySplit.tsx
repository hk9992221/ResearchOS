import { useEffect, useRef, useState, type CSSProperties, type ReactNode } from 'react'
import { Button } from '../../design/components'
import { useT } from '../../i18n'
import { readStorage, writeStorage } from '../../lib/storage'
import styles from './notes.module.css'

export function StudySplit({ open, storageKey, primary, secondary }: {
  open: boolean; storageKey: string; primary: ReactNode; secondary: ReactNode
}) {
  const t = useT()
  const shell = useRef<HTMLDivElement>(null)
  const [width, setWidth] = useState(42)
  const [shown, setShown] = useState<'main' | 'reader'>('main')
  useEffect(() => {
    const value = Number(readStorage(storageKey))
    setWidth(value >= 25 && value <= 65 ? value : 42)
  }, [storageKey])
  const resize = (next: number) => {
    const value = Math.round(Math.min(65, Math.max(25, next)))
    setWidth(value)
    writeStorage(storageKey, String(value))
  }
  return <div ref={shell} className={styles.studySplit} data-open={open} data-shown={shown}
    style={{ '--study-width': width + '%' } as CSSProperties}>
    {open && <div className={styles.studySwitch}>
      <Button size="sm" aria-pressed={shown === 'main'} onClick={() => setShown('main')}>{t('lecture.main_note')}</Button>
      <Button size="sm" aria-pressed={shown === 'reader'} onClick={() => setShown('reader')}>{t('lecture.second_pane')}</Button>
    </div>}
    <div className={styles.studyPrimary}>{primary}</div>
    {open && <div className={styles.studyHandle} role="separator" tabIndex={0} aria-orientation="vertical"
      aria-label={t('lecture.resize_pane')} aria-valuemin={25} aria-valuemax={65} aria-valuenow={width}
      onDoubleClick={() => resize(42)}
      onPointerDown={event => {
        if (event.button === 0) event.currentTarget.setPointerCapture(event.pointerId)
      }}
      onPointerMove={event => {
        if (!event.currentTarget.hasPointerCapture(event.pointerId)) return
        const rect = shell.current?.getBoundingClientRect()
        if (rect && rect.width > 0) resize((rect.right - event.clientX) / rect.width * 100)
      }}
      onKeyDown={event => {
        if (event.key === 'ArrowLeft') resize(width + 2)
        else if (event.key === 'ArrowRight') resize(width - 2)
        else return
        event.preventDefault()
      }} />}
    <div className={styles.studySecondary} hidden={!open}>{secondary}</div>
  </div>
}
