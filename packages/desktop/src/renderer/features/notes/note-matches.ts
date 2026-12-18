export interface NoteJump {
  query: string
  heading: string
  offset?: number
  cursor?: number
  annotation?: string
  block?: string
}

export interface TextHit { from: number; to: number }

/** The index counts Unicode code points. CodeMirror counts UTF-16 code units. */
function editorOffset(text: string, offset?: number): number | null {
  if (offset === undefined || !Number.isSafeInteger(offset) || offset < 0) return null
  let count = 0
  let position = 0
  for (const rune of text) {
    if (count === offset) break
    position += rune.length
    ++count
  }
  return count === offset ? position : null
}

export function noteMatches(text: string, query: string, offset: number | undefined, heading: string) {
  let anchor = editorOffset(text, offset)
  if (anchor === null && heading) {
    const title = heading.split(' > ').at(-1)?.trim()
    for (const line of text.matchAll(/^#{1,6}[ \t]+(.+)$/gm)) {
      if (line[1]?.trim() === title) {
        anchor = line.index
        break
      }
    }
  }
  anchor ??= 0
  // Keep only UTF-16 start positions. A single-letter search can match millions of times.
  let offsets = new Uint32Array(0)
  let count = 0
  let index = -1
  if (query) {
    const literal = query.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
    const pattern = new RegExp(literal, 'giu')
    while (pattern.test(text)) {
      if (count === offsets.length) {
        const larger = new Uint32Array(Math.max(64, count * 2))
        larger.set(offsets)
        offsets = larger
      }
      if (index < 0 && pattern.lastIndex > anchor) index = count
      offsets[count++] = pattern.lastIndex - query.length
    }
  }
  const hits = offsets.subarray(0, count)
  const at = (position: number): TextHit | undefined => {
    const from = hits[position]
    return from === undefined ? undefined : { from, to: from + query.length }
  }
  return { hits, at, anchor, index: index < 0 ? Math.max(0, count - 1) : index }
}
