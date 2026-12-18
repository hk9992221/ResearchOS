import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent
} from 'react'
import { createPortal } from 'react-dom'
import { MoreHorizontal, type LucideIcon } from 'lucide-react'

import { IconButton } from './IconButton'
import styles from './Menu.module.css'

export interface MenuItem {
  readonly id: string
  readonly label: string
  readonly icon?: LucideIcon
  /** Destructive commands read in the danger color. */
  readonly danger?: boolean
  readonly disabled?: boolean
  readonly onSelect: () => void
}

export interface MenuProps {
  /** Accessible name shared by the trigger and the popup. */
  readonly label: string
  readonly items: readonly MenuItem[]
  readonly triggerIcon?: LucideIcon
}

/** Keeps the popup inside the window; flips above the trigger when it would overflow. */
function placePopup(trigger: HTMLElement, popup: HTMLElement): { top: number; left: number } {
  const gap = 4
  const margin = 8
  const anchor = trigger.getBoundingClientRect()
  const size = popup.getBoundingClientRect()
  const maxTop = window.innerHeight - size.height - margin
  const below = anchor.bottom + gap
  const above = anchor.top - gap - size.height
  const top = below > maxTop && above >= margin ? above : Math.max(margin, Math.min(below, maxTop))
  const left = Math.max(margin, Math.min(anchor.right - size.width, window.innerWidth - size.width - margin))
  return { top, left }
}

/**
 * Menu collapses low-frequency commands behind one icon trigger. The popup is
 * portaled so no scroll container can clip it, follows the trigger while the
 * page scrolls, and is fully keyboard driven: arrows move, Enter selects,
 * Escape closes and returns focus to the trigger.
 */
export function Menu({ label, items, triggerIcon = MoreHorizontal }: MenuProps): JSX.Element {
  const [open, setOpen] = useState(false)
  const [position, setPosition] = useState<{ top: number; left: number } | null>(null)
  const triggerRef = useRef<HTMLSpanElement>(null)
  const popupRef = useRef<HTMLDivElement>(null)

  const close = useCallback((returnFocus: boolean): void => {
    setOpen(false)
    if (returnFocus) triggerRef.current?.querySelector('button')?.focus()
  }, [])

  const place = useCallback((): void => {
    const trigger = triggerRef.current
    const popup = popupRef.current
    if (trigger === null || popup === null) return
    setPosition(placePopup(trigger, popup))
  }, [])

  useLayoutEffect(() => {
    if (open) place()
  }, [open, place])

  useEffect(() => {
    if (!open) return
    const onPointerDown = (event: MouseEvent): void => {
      const target = event.target as Node
      if (popupRef.current?.contains(target) === true) return
      if (triggerRef.current?.contains(target) === true) return
      close(false)
    }
    const onScrollOrResize = (): void => place()
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.stopPropagation()
        close(true)
      }
    }
    document.addEventListener('mousedown', onPointerDown)
    document.addEventListener('keydown', onKeyDown)
    window.addEventListener('scroll', onScrollOrResize, true)
    window.addEventListener('resize', onScrollOrResize)
    popupRef.current?.querySelector<HTMLElement>('button:not(:disabled)')?.focus()
    return () => {
      document.removeEventListener('mousedown', onPointerDown)
      document.removeEventListener('keydown', onKeyDown)
      window.removeEventListener('scroll', onScrollOrResize, true)
      window.removeEventListener('resize', onScrollOrResize)
    }
  }, [open, close, place])

  const moveFocus = (
    event: ReactKeyboardEvent<HTMLDivElement>,
    delta: number | 'first' | 'last'
  ): void => {
    const buttons = Array.from(popupRef.current?.querySelectorAll<HTMLButtonElement>('button:not(:disabled)') ?? [])
    if (buttons.length === 0) return
    event.preventDefault()
    const current = buttons.findIndex((button) => button === document.activeElement)
    const next =
      delta === 'first'
        ? 0
        : delta === 'last'
          ? buttons.length - 1
          : (current + delta + buttons.length) % buttons.length
    buttons[next]?.focus()
  }

  const onMenuKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>): void => {
    if (event.key === 'ArrowDown') moveFocus(event, 1)
    else if (event.key === 'ArrowUp') moveFocus(event, -1)
    else if (event.key === 'Home') moveFocus(event, 'first')
    else if (event.key === 'End') moveFocus(event, 'last')
    else if (event.key === 'Tab') close(true)
  }

  return (
    <>
      <span className={styles.root} ref={triggerRef}>
        <IconButton
          icon={triggerIcon}
          label={label}
          active={open}
          aria-haspopup="menu"
          aria-expanded={open}
          onClick={() => setOpen((value) => !value)}
          onKeyDown={(event) => {
            if (event.key === 'ArrowDown') {
              event.preventDefault()
              setOpen(true)
            }
          }}
        />
      </span>
      {open &&
        createPortal(
          <div
            ref={popupRef}
            className={styles.popup}
            role="menu"
            aria-label={label}
            style={position === null ? { top: -9999, left: -9999 } : { top: position.top, left: position.left }}
            onKeyDown={onMenuKeyDown}
          >
            {items.map((item) => {
              const Icon = item.icon
              return (
                <button
                  key={item.id}
                  type="button"
                  role="menuitem"
                  tabIndex={-1}
                  disabled={item.disabled}
                  className={[styles.item, item.danger === true ? styles.itemDanger : ''].join(' ')}
                  onClick={() => {
                    close(true)
                    item.onSelect()
                  }}
                >
                  {Icon !== undefined && <Icon aria-hidden="true" className={styles.itemIcon} strokeWidth={2} />}
                  <span>{item.label}</span>
                </button>
              )
            })}
          </div>,
          document.body
        )}
    </>
  )
}
