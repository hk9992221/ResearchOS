/** Local calendar dates are inclusive. Construct the next local midnight
 * before subtracting a millisecond so daylight-saving days remain correct. */
export function provenanceDateRange(fromDay: string, toDay: string): {
  from?: string
  to?: string
  error?: 'invalid' | 'order'
} {
  const local = (value: string): Date | null => {
    if (!/^\d{4}-\d{2}-\d{2}$/u.test(value)) return null
    const [year, month, day] = value.split('-').map(Number)
    const date = new Date(0)
    date.setFullYear(year!, month! - 1, day!)
    date.setHours(0, 0, 0, 0)
    return date.getFullYear() === year && date.getMonth() + 1 === month && date.getDate() === day ? date : null
  }
  const from = fromDay ? local(fromDay) : null
  const to = toDay ? local(toDay) : null
  if ((fromDay && !from) || (toDay && !to)) return { error: 'invalid' }
  if (from && to && from > to) return { error: 'order' }
  if (to) {
    to.setDate(to.getDate() + 1)
    to.setHours(0, 0, 0, 0)
    to.setTime(to.getTime() - 1)
  }
  return { ...(from ? { from: from.toISOString() } : {}), ...(to ? { to: to.toISOString() } : {}) }
}
