export interface TextRun {
  readonly str: string
  readonly hasEOL?: boolean
}

interface MappedCharacter {
  text: string
  start: number
  end: number
}

export interface PageText {
  readonly raw: string
  readonly normalized: string
  readonly map: readonly MappedCharacter[]
}

export interface FindHit {
  readonly page: number
  readonly start: number
  readonly end: number
  readonly context: string
}

const eastAsian = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]/u

// Positions refer to code points in the original PDF.js runs concatenated in
// reading order. Synthetic line breaks contribute no offset to the DOM.
export function pageText(runs: readonly TextRun[]): PageText {
  const characters: MappedCharacter[] = []
  let offset = 0
  let raw = ''
  for (const run of runs) {
    raw += run.str
    for (const text of run.str) {
      characters.push({ text, start: offset, end: ++offset })
    }
    if (run.hasEOL) characters.push({ text: ' ', start: offset, end: offset })
  }
  const collapsed: MappedCharacter[] = []
  for (const character of characters) {
    const previous = collapsed.at(-1)
    if (/\s/u.test(character.text)) {
      if (previous?.text === ' ') previous.end = character.end
      else collapsed.push({ ...character, text: ' ' })
    } else {
      collapsed.push(character)
    }
  }
  const map: MappedCharacter[] = []
  for (let index = 0; index < collapsed.length; index++) {
    const character = collapsed[index]!
    if (character.text === ' ' && eastAsian.test(collapsed[index - 1]?.text ?? '') &&
        eastAsian.test(collapsed[index + 1]?.text ?? '')) continue
    // String matching uses UTF-16. Keep a reverse position for every unit,
    // including case-fold expansions and supplementary-plane characters.
    const folded = character.text.toLowerCase()
    for (let unit = 0; unit < folded.length; unit++) {
      map.push({ ...character, text: folded[unit]! })
    }
  }
  return { raw, normalized: map.map(({ text }) => text).join(''), map }
}

export function findPage(text: PageText, query: string, page: number): FindHit[] {
  const needle = pageText([{ str: query }]).normalized.trim()
  if (!needle) return []
  const literal = needle.replace(/[.*+?^$(){}|[\]\\]/gu, '\\$&').replace(/ +/gu, ' *')
  const raw = Array.from(text.raw)
  const hits: FindHit[] = []
  for (const match of text.normalized.matchAll(new RegExp(literal, 'gu'))) {
    const start = text.map[match.index]?.start
    const end = text.map[match.index + match[0].length - 1]?.end
    if (start === undefined || end === undefined || start === end) continue
    if (hits.at(-1)?.start === start && hits.at(-1)?.end === end) continue
    hits.push({
      page, start, end,
      context: raw.slice(Math.max(0, start - 30), Math.min(raw.length, end + 45)).join('').replace(/\s+/gu, ' ')
    })
  }
  return hits
}

export function isTextRun(item: unknown): item is TextRun {
  return typeof item === 'object' && item !== null && 'str' in item && typeof item.str === 'string'
}
