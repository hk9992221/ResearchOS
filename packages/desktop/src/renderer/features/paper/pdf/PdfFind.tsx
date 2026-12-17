import { useLayoutEffect, useState } from 'react'

import { iconFor } from '../../../app/icons'
import { IconButton } from '../../../design/components'
import { useT } from '../../../i18n'
import styles from '../paper.module.css'

export interface PageSearch {
  query: string
  offset: number
}

interface Matches {
  groups: HTMLElement[][]
  nearest: number
}

const empty: Matches = { groups: [], nearest: 0 }

// A word can span multiple positioned PDF.js runs. Wrap only the matching
// text so the browser still owns selection, line layout and glyph placement.
function markMatches(layer: HTMLElement, { query, offset }: PageSearch): Matches {
  const needle = query.trim()
  if (!needle) return empty
  const text = layer.textContent ?? ''
  const literal = needle.replace(/[.*+?^$()|[\]\\]/gu, '\\$&').replace(/\s+/gu, '\\s*')
  const hits = Array.from(text.matchAll(new RegExp(literal, 'giu')))
  if (hits.length === 0) return empty

  // Search offsets count Unicode code points. The DOM and match indices use UTF-16.
  const target = offset > 0 ? Array.from(text).slice(0, offset).join('').length : 0
  let nearest = 0
  let distance = Infinity
  const groups = hits.map((hit, index): HTMLElement[] => {
    const delta = Math.abs(hit.index - target)
    if (delta < distance) {
      distance = delta
      nearest = index
    }
    return []
  })
  const walker = document.createTreeWalker(layer, NodeFilter.SHOW_TEXT)
  const nodes: Text[] = []
  for (let node = walker.nextNode(); node; node = walker.nextNode()) nodes.push(node as Text)
  let base = 0
  let index = 0
  for (const node of nodes) {
    const end = base + node.length
    let from = 0
    const fragment = document.createDocumentFragment()
    for (let hit = hits[index]; hit && hit.index < end; hit = hits[index]) {
      const start = Math.max(hit.index - base, 0)
      const until = hit.index + hit[0].length
      if (start > from) fragment.append(node.data.slice(from, start))
      from = Math.min(until, end) - base
      const mark = document.createElement('mark')
      mark.textContent = node.data.slice(start, from)
      groups[index]?.push(mark)
      fragment.append(mark)
      if (until > end) break
      index++
    }
    if (from > 0) {
      fragment.append(node.data.slice(from))
      node.replaceWith(fragment)
    }
    if (index === hits.length) break
    base = end
  }
  return { groups, nearest }
}

export function PdfFind({ layer, search, onChange }: {
  layer: { element: HTMLElement } | null
  search: PageSearch
  onChange: (search: PageSearch | null) => void
}): JSX.Element {
  const t = useT()
  const [matches, setMatches] = useState(empty)
  const [chosen, setChosen] = useState<number | null>(null)
  const count = matches.groups.length
  const active = chosen !== null && chosen < count ? chosen : matches.nearest
  const move = (delta: number): void => {
    if (count > 0) setChosen((active + delta + count) % count)
  }

  useLayoutEffect(() => {
    if (!layer) {
      setMatches(empty)
      return
    }
    const result = markMatches(layer.element, search)
    setMatches(result)
    return () => {
      for (const group of result.groups) {
        for (const mark of group) mark.replaceWith(mark.textContent ?? '')
      }
      if (result.groups.length > 0) layer.element.normalize()
    }
  }, [layer, search])

  useLayoutEffect(() => {
    const parts = matches.groups[active]
    if (!parts) return
    parts.forEach((part) => part.setAttribute('aria-current', 'true'))
    parts[0]?.scrollIntoView?.({ block: 'center', inline: 'center' })
    return () => parts.forEach((part) => part.removeAttribute('aria-current'))
  }, [matches, active])

  return (
    <div className={styles.toolbar} role="search">
      <input
        className={styles.pdfSearch}
        type="search"
        autoFocus={!search.query}
        aria-label={t('pages.pdf.find')}
        placeholder={t('pages.pdf.find')}
        value={search.query}
        onChange={(event) => {
          setChosen(null)
          onChange({ query: event.target.value, offset: 0 })
        }}
        onKeyDown={(event) => {
          if (event.key === 'Escape') onChange(null)
          if (event.key === 'Enter') move(event.shiftKey ? -1 : 1)
        }}
      />
      <span className={styles.pageTotal} aria-live="polite">{count ? active + 1 : 0} / {count}</span>
      <IconButton icon={iconFor('chevronUp')} label={t('pages.pdf.prev_match')} size="sm"
        disabled={count < 2} onClick={() => move(-1)} />
      <IconButton icon={iconFor('chevronDown')} label={t('pages.pdf.next_match')} size="sm"
        disabled={count < 2} onClick={() => move(1)} />
      <IconButton icon={iconFor('close')} label={t('pages.pdf.close_find')} size="sm"
        onClick={() => onChange(null)} />
    </div>
  )
}
