/**
 * WCAG 2.x contrast helpers.
 *
 * The palette values are the ones in tokens.css, which follow ui_plan.md
 * §2.1 and §2.2. They exist here in TypeScript so the design system can be
 * checked by tests and so a component that paints text on an accent or
 * status fill picks the darker of black and white, the way the Go UI did
 * (`Color.ReadableText`).
 *
 * This module never invents a color: it only measures the tokens.
 */

export interface Rgb {
  readonly r: number
  readonly g: number
  readonly b: number
}

/** The light palette of ui_plan.md §2.1. Keys are the CSS custom properties. */
export const LIGHT_PALETTE = {
  'bg-canvas': '#F4F6F9',
  'bg-surface': '#FFFFFF',
  'bg-subtle': '#EEF1F6',
  'bg-hover': '#E9EDF3',
  'bg-active': '#E1E7F0',
  'border-subtle': '#EEF1F5',
  'border-default': '#E1E6EE',
  'border-strong': '#C9D1DD',
  'text-primary': '#1B2130',
  'text-secondary': '#4D586B',
  'text-muted': '#6B7588',
  'accent-default': '#3B5BDB',
  'accent-hover': '#3049C0',
  'accent-subtle': '#E9EDFD',
  'accent-border': '#C3CDF8',
  'status-success': '#157F4B',
  'status-warning': '#B25E09',
  'status-danger': '#C0322B',
  'status-info': '#1D64C8',
  'status-success-subtle': '#E6F5EC',
  'status-warning-subtle': '#FDF0DF',
  'status-danger-subtle': '#FDECEB',
  'status-info-subtle': '#E7F0FD'
} as const

/** The dark palette of ui_plan.md §2.2. */
export const DARK_PALETTE = {
  'bg-canvas': '#0E1014',
  'bg-surface': '#161A21',
  'bg-subtle': '#1C2029',
  'bg-hover': '#232833',
  'bg-active': '#2A303C',
  'border-subtle': '#212631',
  'border-default': '#2B313C',
  'border-strong': '#3B4350',
  'text-primary': '#E8ECF3',
  'text-secondary': '#A6B0C0',
  'text-muted': '#7F8A9C',
  'accent-default': '#7F9BFF',
  'accent-hover': '#9DB1FF',
  'accent-subtle': '#1E2748',
  'accent-border': '#33406E',
  'status-success': '#4ECB86',
  'status-warning': '#F5B55C',
  'status-danger': '#FF8F85',
  'status-info': '#7FB8FF',
  'status-success-subtle': '#12261C',
  'status-warning-subtle': '#2A2012',
  'status-danger-subtle': '#2C1817',
  'status-info-subtle': '#132238'
} as const

export type PaletteName = keyof typeof LIGHT_PALETTE

/** parseHex accepts #RRGGBB or #RRGGBBAA, as tokens.go does. */
export function parseHex(hex: string): Rgb {
  const match = /^#?([0-9a-f]{6})(?:[0-9a-f]{2})?$/i.exec(hex.trim())
  if (match === null || match[1] === undefined) {
    throw new Error(`invalid color literal: ${hex}`)
  }
  const value = Number.parseInt(match[1], 16)
  return { r: (value >> 16) & 0xff, g: (value >> 8) & 0xff, b: value & 0xff }
}

function channelLuminance(channel: number): number {
  const s = channel / 255
  return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4)
}

/** relativeLuminance is the WCAG 2.x relative luminance, 0 to 1. */
export function relativeLuminance(color: Rgb | string): number {
  const c = typeof color === 'string' ? parseHex(color) : color
  return (
    0.2126 * channelLuminance(c.r) +
    0.7152 * channelLuminance(c.g) +
    0.0722 * channelLuminance(c.b)
  )
}

/** contrastRatio returns the WCAG contrast ratio between two colors, 1 to 21. */
export function contrastRatio(a: Rgb | string, b: Rgb | string): number {
  const la = relativeLuminance(a)
  const lb = relativeLuminance(b)
  const [l1, l2] = la >= lb ? [la, lb] : [lb, la]
  return (l1 + 0.05) / (l2 + 0.05)
}

/** meetsAA reports the WCAG AA threshold; large text may use 3:1. */
export function meetsAA(ratio: number, large = false): boolean {
  return ratio >= (large ? 3 : 4.5)
}

/**
 * readableText returns the text color with the higher contrast on a fill, the
 * same choice `Color.ReadableText` makes in the Go UI.
 */
export function readableText(background: Rgb | string): '#111318' | '#FFFFFF' {
  const dark = '#111318'
  const light = '#FFFFFF'
  return contrastRatio(dark, background) >= contrastRatio(light, background) ? dark : light
}

/** paletteContrast is a convenience for tests: ratio of two named tokens. */
export function paletteContrast(
  palette: Record<PaletteName, string>,
  fg: PaletteName,
  bg: PaletteName
): number {
  return contrastRatio(palette[fg], palette[bg])
}