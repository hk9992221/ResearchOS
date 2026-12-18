/**
 * formatDateTime renders an ISO instant in the active language's local format
 * (2026/12/18 00:40:47). Unparsable input is returned unchanged, so a raw value
 * stays visible instead of turning into "Invalid Date".
 */
export function formatDateTime(iso: string, locale?: string): string {
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) return iso
  return date.toLocaleString(locale)
}
