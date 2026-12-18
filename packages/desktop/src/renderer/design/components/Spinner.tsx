import styles from './Spinner.module.css'

export interface SpinnerProps {
  readonly size?: number
  /** Accessible name; omit for a decorative spinner next to its own label. */
  readonly label?: string
}

/**
 * Spinner is the indeterminate progress glyph: a button in flight, an inline
 * refresh. It inherits the current text color, so a caller never picks a hue.
 */
export function Spinner({ size = 14, label }: SpinnerProps): JSX.Element {
  return (
    <span
      className={styles.spinner}
      style={{ width: size, height: size }}
      role={label === undefined ? undefined : 'status'}
      aria-label={label}
      aria-hidden={label === undefined ? true : undefined}
    />
  )
}
