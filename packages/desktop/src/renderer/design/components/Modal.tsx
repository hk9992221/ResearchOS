import {
  useEffect,
  useId,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode
} from 'react'
import { createPortal } from 'react-dom'
import { X } from 'lucide-react'

import { useOptionalT } from '../../i18n'
import { IconButton } from './IconButton'
import styles from './Modal.module.css'

export interface ModalProps {
  readonly open: boolean
  readonly title: ReactNode
  readonly headerActions?: ReactNode
  readonly onClose: () => void
  readonly children?: ReactNode
  readonly footer?: ReactNode
  /**
   * Escape, the backdrop and the close control dismiss the dialog.
   * Destructive confirmations pass false: the only way out is an explicit
   * Cancel, so a stray keypress cannot dismiss the question being answered.
   */
  readonly escapeCloses?: boolean
  readonly width?: number
  /** Accessible name of the close control; defaults to the host wording. */
  readonly closeLabel?: string
}

const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])'

/** How long the exit transition runs before the dialog unmounts. */
const EXIT_MS = 180

/**
 * Modal is the shared dialog: a scrim over the window, a titled panel with a
 * close control, focus moved to the first control on open and returned on
 * close, Escape to dismiss when the question is not destructive, and Tab kept
 * inside the panel. It enters and leaves with the shared motion tokens.
 */
export function Modal({
  open,
  title,
  headerActions,
  onClose,
  children,
  footer,
  escapeCloses = true,
  width,
  closeLabel
}: ModalProps): JSX.Element | null {
  const t = useOptionalT()
  const titleId = useId()
  const panelRef = useRef<HTMLDivElement>(null)
  const bodyRef = useRef<HTMLDivElement>(null)
  const restoreRef = useRef<HTMLElement | null>(null)
  const [rendered, setRendered] = useState(open)
  const [closing, setClosing] = useState(false)

  useEffect(() => {
    if (open) {
      setRendered(true)
      setClosing(false)
      return
    }
    if (!rendered) return
    setClosing(true)
    const timer = window.setTimeout(() => {
      setRendered(false)
      setClosing(false)
    }, EXIT_MS)
    return () => window.clearTimeout(timer)
  }, [open, rendered])

  useEffect(() => {
    if (!open) return
    restoreRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null
    const panel = panelRef.current
    if (panel !== null) {
      const target =
        panel.querySelector<HTMLElement>('[data-autofocus]') ??
        bodyRef.current?.querySelector<HTMLElement>(FOCUSABLE) ??
        panel
      target.focus()
    }
    return () => {
      const target = restoreRef.current
      if (target !== null && document.contains(target)) target.focus()
    }
  }, [open])

  useEffect(() => {
    if (!open || !escapeCloses) return
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.stopPropagation()
        onClose()
      }
    }
    document.addEventListener('keydown', onKeyDown)
    return () => document.removeEventListener('keydown', onKeyDown)
  }, [open, escapeCloses, onClose])

  if ((!open && !rendered) || typeof document === 'undefined') return null

  const onKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>): void => {
    if (event.key !== 'Tab') return
    const panel = panelRef.current
    if (panel === null) return
    const items = Array.from(panel.querySelectorAll<HTMLElement>(FOCUSABLE))
    if (items.length === 0) {
      event.preventDefault()
      panel.focus()
      return
    }
    const first = items[0]
    const last = items[items.length - 1]
    if (first === undefined || last === undefined) return
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault()
      last.focus()
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault()
      first.focus()
    }
  }

  return createPortal(
    <div
      className={closing ? `${styles.backdrop} ${styles.backdropClosing}` : styles.backdrop}
      onMouseDown={(event) => {
        if (escapeCloses && event.target === event.currentTarget) onClose()
      }}
    >
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        className={closing ? `${styles.panel} ${styles.panelClosing}` : styles.panel}
        style={width === undefined ? undefined : { width }}
        onKeyDown={onKeyDown}
      >
        <header className={styles.header}>
          <h2 id={titleId} className={styles.title}>
            {title}
          </h2>
          {headerActions}
          {escapeCloses && (
            <IconButton
              icon={X}
              label={closeLabel ?? t('common.close')}
              size="sm"
              className={styles.close}
              onClick={onClose}
            />
          )}
        </header>
        {children !== undefined && (
          <div ref={bodyRef} className={styles.body}>
            {children}
          </div>
        )}
        {footer !== undefined && <footer className={styles.footer}>{footer}</footer>}
      </div>
    </div>,
    document.body
  )
}
