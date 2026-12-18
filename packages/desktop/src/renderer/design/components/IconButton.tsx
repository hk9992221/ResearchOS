import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ButtonHTMLAttributes
} from 'react'
import { createPortal } from 'react-dom'
import type { LucideIcon } from 'lucide-react'

import styles from './IconButton.module.css'

export type IconButtonVariant = 'ghost' | 'secondary'
export type IconButtonSize = 'md' | 'sm' | 'nav'
export type TooltipSide = 'top' | 'bottom' | 'left' | 'right'

export interface IconButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  readonly icon: LucideIcon
  /** Accessible name: icon buttons never ship without one. */
  readonly label: string
  /** Hover/focus tooltip; defaults to the accessible name. */
  readonly tooltip?: string
  readonly tooltipSide?: TooltipSide
  readonly variant?: IconButtonVariant
  readonly size?: IconButtonSize
  readonly active?: boolean
}

/** Gap between the control and its tooltip, and the margin kept from the window edge. */
const GAP = 6
const EDGE = 8
const OFFSCREEN = -9999

interface TipPlacement {
  readonly top: number
  readonly left: number
  readonly side: TooltipSide
}

/**
 * place puts the tooltip on its preferred side, flips it to the opposite side
 * when it would leave the window and clamps it inside the window. The result
 * is in viewport coordinates because the tooltip is portaled to the body: one
 * drawn inside the control is clipped by, and widens, every scroll container
 * around it.
 */
function place(
  anchor: DOMRect,
  tip: { readonly width: number; readonly height: number },
  preferred: TooltipSide
): TipPlacement {
  let side = preferred
  if (side === 'top' && anchor.top - GAP - tip.height < EDGE) side = 'bottom'
  else if (side === 'bottom' && anchor.bottom + GAP + tip.height > window.innerHeight - EDGE) side = 'top'
  else if (side === 'left' && anchor.left - GAP - tip.width < EDGE) side = 'right'
  else if (side === 'right' && anchor.right + GAP + tip.width > window.innerWidth - EDGE) side = 'left'

  const centerX = anchor.left + anchor.width / 2 - tip.width / 2
  const centerY = anchor.top + anchor.height / 2 - tip.height / 2
  const top = side === 'top' ? anchor.top - GAP - tip.height : side === 'bottom' ? anchor.bottom + GAP : centerY
  const left = side === 'left' ? anchor.left - GAP - tip.width : side === 'right' ? anchor.right + GAP : centerX
  const maxTop = Math.max(EDGE, window.innerHeight - tip.height - EDGE)
  const maxLeft = Math.max(EDGE, window.innerWidth - tip.width - EDGE)
  return {
    top: Math.min(Math.max(top, EDGE), maxTop),
    left: Math.min(Math.max(left, EDGE), maxLeft),
    side
  }
}

/**
 * IconButton is an icon-only control with a name. The tooltip is drawn by the
 * component (not the native title) so it matches the theme and appears on
 * keyboard focus as well as hover.
 */
export function IconButton({
  icon: Icon,
  label,
  tooltip,
  tooltipSide = 'bottom',
  variant = 'ghost',
  size = 'md',
  active = false,
  className,
  type = 'button',
  onMouseEnter,
  onMouseLeave,
  onFocus,
  onBlur,
  ...rest
}: IconButtonProps): JSX.Element {
  const buttonRef = useRef<HTMLButtonElement>(null)
  const tipRef = useRef<HTMLDivElement>(null)
  const tipId = useId()
  const [tip, setTip] = useState<TipPlacement | null>(null)
  const text = tooltip ?? label
  // An open popup already explains the control; its tooltip would sit under it.
  const expanded = rest['aria-expanded'] === true || rest['aria-expanded'] === 'true'

  const show = useCallback((): void => {
    setTip(expanded ? null : { top: OFFSCREEN, left: OFFSCREEN, side: tooltipSide })
  }, [expanded, tooltipSide])
  const hide = useCallback((): void => setTip(null), [])

  // The tooltip is first rendered off-screen so it can be measured, then moved
  // before the browser paints: a tooltip at the wrong place is never visible.
  useLayoutEffect(() => {
    if (tip === null) return
    const button = buttonRef.current
    const element = tipRef.current
    if (button === null || element === null) return
    const next = place(
      button.getBoundingClientRect(),
      { width: element.offsetWidth, height: element.offsetHeight },
      tooltipSide
    )
    setTip((current) =>
      current !== null && current.top === next.top && current.left === next.left && current.side === next.side
        ? current
        : next
    )
  }, [tip, tooltipSide])

  // A fixed tooltip cannot follow its control, so anything that moves the
  // control closes it.
  useEffect(() => {
    if (tip === null) return
    const onKey = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') hide()
    }
    window.addEventListener('scroll', hide, true)
    window.addEventListener('resize', hide)
    window.addEventListener('keydown', onKey)
    return () => {
      window.removeEventListener('scroll', hide, true)
      window.removeEventListener('resize', hide)
      window.removeEventListener('keydown', onKey)
    }
  }, [tip, hide])

  return (
    <>
      <button
        {...rest}
        ref={buttonRef}
        type={type}
        aria-label={label}
        aria-pressed={active ? true : undefined}
        aria-describedby={rest['aria-describedby'] ?? (tip !== null ? tipId : undefined)}
        className={[
          styles.button,
          styles[variant],
          styles[size],
          active ? styles.active : '',
          className ?? ''
        ].join(' ')}
        onMouseEnter={(event) => {
          onMouseEnter?.(event)
          show()
        }}
        onMouseLeave={(event) => {
          onMouseLeave?.(event)
          hide()
        }}
        onFocus={(event) => {
          onFocus?.(event)
          if (event.currentTarget.matches(':focus-visible')) show()
        }}
        onBlur={(event) => {
          onBlur?.(event)
          hide()
        }}
      >
        <Icon aria-hidden="true" strokeWidth={2} />
      </button>
      {tip !== null &&
        createPortal(
          <div
            ref={tipRef}
            id={tipId}
            role="tooltip"
            className={styles.tooltip}
            data-side={tip.side}
            style={{ top: tip.top, left: tip.left }}
          >
            {text}
          </div>,
          document.body
        )}
    </>
  )
}
