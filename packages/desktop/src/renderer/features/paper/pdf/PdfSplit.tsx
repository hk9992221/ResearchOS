import { useRef, useState, type CSSProperties, type ReactNode } from 'react'

import { useT } from '../../../i18n'
import styles from '../paper.module.css'

const min = 22
const max = 55
const defaultWidth = 34

export function PdfSplit({ expanded, children: [viewer, sidebar] }: {
  expanded: boolean
  children: [ReactNode, ReactNode]
}): JSX.Element {
  const t = useT()
  const shell = useRef<HTMLDivElement>(null)
  const [width, setWidth] = useState(defaultWidth)
  const resize = (next: number): void => setWidth(Math.max(min, Math.min(max, Math.round(next))))
  return (
    <div
      ref={shell}
      className={`${styles.pdfShell} ${styles.pdfSplit}`}
      data-expanded={expanded}
      style={{ '--pdf-panel-width': width + '%' } as CSSProperties}
    >
      {viewer}
      {expanded && (
        <div
          className={styles.pdfHandle}
          role="separator"
          tabIndex={0}
          aria-label={t('pages.pdf.resize_sidebar')}
          aria-orientation="vertical"
          aria-valuemin={min}
          aria-valuemax={max}
          aria-valuenow={width}
          aria-valuetext={width + '%'}
          onDoubleClick={() => setWidth(defaultWidth)}
          onPointerDown={(event) => {
            if (event.button !== 0) return
            event.currentTarget.setPointerCapture(event.pointerId)
          }}
          onPointerMove={(event) => {
            if (!event.currentTarget.hasPointerCapture(event.pointerId)) return
            const rect = shell.current?.getBoundingClientRect()
            if (rect && rect.width > 0) resize(((rect.right - event.clientX) / rect.width) * 100)
          }}
          onKeyDown={(event) => {
            if (event.key === 'ArrowLeft') resize(width + 2)
            else if (event.key === 'ArrowRight') resize(width - 2)
            else if (event.key === 'Home') resize(min)
            else if (event.key === 'End') resize(max)
            else return
            event.preventDefault()
          }}
        />
      )}
      {expanded && sidebar}
    </div>
  )
}
