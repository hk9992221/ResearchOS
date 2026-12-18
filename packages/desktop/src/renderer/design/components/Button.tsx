import type { ButtonHTMLAttributes, ReactNode } from 'react'
import type { LucideIcon } from 'lucide-react'

import { Spinner } from './Spinner'
import styles from './Button.module.css'

export type ButtonVariant = 'primary' | 'secondary' | 'ghost' | 'danger'
export type ButtonSize = 'lg' | 'md' | 'sm'

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  readonly variant?: ButtonVariant
  readonly size?: ButtonSize
  readonly icon?: LucideIcon
  /** Shows a spinner in place of the icon and blocks the action while busy. */
  readonly loading?: boolean
  readonly children?: ReactNode
}

/**
 * Button is the one text button of the design system. Variants only choose
 * tokens; no caller passes a color. Without children it becomes a square
 * icon button of the same height.
 */
export function Button({
  variant = 'secondary',
  size = 'md',
  icon: Icon,
  loading = false,
  children,
  className,
  type = 'button',
  disabled,
  ...rest
}: ButtonProps): JSX.Element {
  const hasLabel = children !== undefined && children !== null && children !== false && children !== ''
  return (
    <button
      {...rest}
      type={type}
      disabled={disabled === true || loading}
      aria-busy={loading ? true : undefined}
      className={[
        styles.button,
        styles[variant],
        styles[size],
        hasLabel ? '' : styles.iconOnly,
        className ?? ''
      ].join(' ')}
    >
      {loading ? (
        <Spinner size={size === 'sm' ? 12 : 14} />
      ) : (
        Icon !== undefined && <Icon aria-hidden="true" className={styles.icon} strokeWidth={2} />
      )}
      {hasLabel && <span className={styles.label}>{children}</span>}
    </button>
  )
}
