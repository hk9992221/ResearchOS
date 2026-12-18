export interface BlockLocation {
  id: string
  heading?: string
  from: number
  to: number
}

const marker = /^<!-- ros-block:([0-9a-f-]{36}) -->[ \t]*\r?$/gmu

function lastHeading(text: string, position: number): string | undefined {
  return [...text.slice(0, position).matchAll(/^#{1,6}[ \t]+(.+)$/gmu)].at(-1)?.[1]?.trim()
}

function blockBounds(text: string, start: number): { from: number; to: number } {
  const cursor = Math.max(0, Math.min(start, text.length))
  let from = text.lastIndexOf('\n', cursor - 1) + 1
  let to = text.indexOf('\n', cursor)
  if (to < 0) to = text.length
  // A displayed equation, including internal blank lines, is one block.
  const delimiters = [...text.matchAll(/^\$\$[ \t]*\r?$/gmu)]
  const before = delimiters.findIndex((item, i) => i % 2 === 0 && item.index <= cursor &&
    (delimiters[i + 1]?.index ?? -1) + 2 >= cursor)
  if (before >= 0) return { from: delimiters[before]!.index, to: delimiters[before + 1]!.index + 2 }
  if (/^#{1,6}[ \t]/u.test(text.slice(from, to))) return { from, to }
  const separator = (line: string) => !line.trim() || /^#{1,6}[ \t]|^<!-- ros-block:/u.test(line)
  while (from > 0) {
    const previous = text.lastIndexOf('\n', from - 2) + 1
    if (separator(text.slice(previous, from - 1))) break
    from = previous
  }
  while (to < text.length) {
    const end = text.indexOf('\n', to + 1)
    const next = end < 0 ? text.length : end
    if (separator(text.slice(to + 1, next))) break
    to = next
  }
  return { from, to }
}

export function createBlockReference(text: string, position: number, noteId: string, makeId = () => crypto.randomUUID()): {
  href: string; location: BlockLocation; insertion: { from: number; text: string } | null
} {
  const bounds = blockBounds(text, position)
  const earlier = [...text.slice(0, bounds.from).matchAll(marker)].at(-1)
  const same = earlier && text.slice(earlier.index + earlier[0].length, bounds.from).trim() === ''
  const existing = same && [...text.matchAll(marker)].filter(item => item[1] === earlier[1]).length === 1 ? earlier[1] : undefined
  const id = existing ?? makeId()
  const heading = lastHeading(text, bounds.to)
  const params = new URLSearchParams({ block: id })
  if (heading) params.set('heading', heading)
  const insertion = existing ? null : { from: bounds.from, text: '<!-- ros-block:' + id + ' -->\n' }
  return {
    href: 'ros://note/' + noteId + '#' + params.toString(),
    location: { ...bounds, id, heading },
    insertion
  }
}

export function locateBlockReference(text: string, id: string): BlockLocation | null {
  const matches = [...text.matchAll(marker)].filter(match => match[1] === id)
  if (matches.length !== 1) return null
  const match = matches[0]!
  const start = match.index + match[0].length
  const rest = text.slice(start)
  const first = /[^\s]/u.exec(rest)
  if (!first) return null
  const position = start + first.index
  if (text.slice(position).startsWith('<!-- ros-block:')) return null
  return { ...blockBounds(text, position), id, heading: lastHeading(text, position) }
}

export function numberedEquations(text: string): string {
  // Render sequential numbers on display formulas without altering the user's source.
  let index = 0
  return text.replace(/^\$\$[ \t]*\r?\n([\s\S]*?)\r?\n\$\$[ \t]*\r?$/gmu, (full, formula: string) => {
    index++
    return /\\tag\s*\{/u.test(formula) ? full : '$$\n' + formula + '\\tag{' + index + '}\n$$'
  })
}
