import { useLayoutEffect, useRef, type ReactNode } from 'react'
import katex from 'katex'
import 'katex/dist/katex.min.css'
import type { ReadingAnchor } from '@researchos/shared'
import styles from './ReadingText.module.css'

// Keep the original UTF-16 intervals even when a single glyph replaces a full
// expression. The native annotation store verifies quotes against the document.
export function boundary(node: Node, offset: number, end: boolean) {
  const parent = node instanceof Element ? node : node.parentElement
  const element = parent?.closest<HTMLElement>('[data-quote]')
  if (!element || !parent) return
  const run = parent.closest<HTMLElement>('[data-from]')
  if (run) {
    if (run.hasAttribute('data-atomic')) {
      return { element, offset: Number(end ? run.dataset.to : run.dataset.from) }
    }
    const range = document.createRange()
    range.selectNodeContents(run)
    range.setEnd(node, offset)
    return { element, offset: Number(run.dataset.from) + range.toString().length }
  }
  // Browsers may anchor a selection between two children instead of in a text node.
  const range = document.createRange()
  range.setStart(node, offset)
  range.collapse(true)
  let previous = 0
  for (const part of element.querySelectorAll<HTMLElement>('[data-from]')) {
    if (range.comparePoint(part, 0) >= 0) {
      return { element, offset: end ? previous : Number(part.dataset.from) }
    }
    previous = Number(part.dataset.to)
  }
  return { element, offset: previous }
}

export function Formula({text, display = true}: {text:string; display?:boolean}) {
  const el = useRef<HTMLSpanElement>(null)
  useLayoutEffect(() => {
    const host = el.current
    if (!host) return
    const input = text.trim()
    const pair = [['$$','$$'], ['\\[','\\]'], ['\\(','\\)'], ['$','$']].find(
      ([open,close]) => input.startsWith(open!) && input.endsWith(close!) && input.length > open!.length + close!.length
    )
    const expression = pair ? input.slice(pair[0]!.length, -pair[1]!.length) : input
    try {
      katex.render(expression, host, {displayMode: display, trust:false, throwOnError:true,
        maxSize:12, maxExpand:1000, strict:'ignore'})
    } catch { host.textContent = text }
  }, [text, display])
  return <span className={display ? styles.equation : styles.math} ref={el} aria-label={text} />
}

const entities: Record<string,string> = {
  amp:'&', lt:'<', gt:'>', quot:'"', apos:"'", nbsp:'\u00a0', times:'×', minus:'−',
  deg:'°', plusmn:'±', le:'≤', ge:'≥', middot:'·', ndash:'–', mdash:'—', mu:'μ'
}
function entity(raw: string) {
  const name = raw.slice(1,-1)
  if (!name.startsWith('#')) return entities[name] ?? raw
  const code = Number(name.slice(1).replace(/^x/i,'0x'))
  return code >= 32 && code <= 0x10ffff && !(code >= 0xd800 && code <= 0xdfff)
    ? String.fromCodePoint(code) : raw
}

// Preserve actual paragraph/list boundaries and compound-word hyphens. Treat
// ambiguous Latin breaks as spaces unless the split word also occurs intact.
function lineBreak(text:string, start:number, stop:number, caption:boolean) {
  const before = text.slice(Math.max(0, start-60), start)
  const after = text.slice(stop, stop+60)
  if (/\n\s*\n/.test(text.slice(start,stop)) ||
      /^(?:[-•▪]\s|\d+[.)、]\s|(?:图|表|Fig(?:ure)?\.?|Table)\s*\d)/iu.test(after) ||
      (caption && /[。.!?]$/.test(before) && /^[A-Z\p{Script=Han}]/u.test(after))) return '\n'
  if (/[-\u2010\u2011\u00ad]$/u.test(before)) return ''
  if (/[\p{Script=Han}，。；：、（《【]$/u.test(before) ||
      /^[\p{Script=Han}，。；：、）》】,.;:!?%]/u.test(after)) return ''
  const left = before.match(/[a-z]+$/iu)?.[0] ?? ''
  const right = after.match(/^[a-z]+/u)?.[0] ?? ''
  if (left && right) {
    const word = (left+right).toLowerCase()
    if (left.length + right.length >= 4 && text.length < 12000 &&
        new RegExp('\\b'+word+'\\b','i').test(text)) return ''
    if (/^(?:is|in|of|to|it|as|at|by|on|or|an|the|and|for|under|over|with|from|into|that|this|which|where|when|between|through)$/u.test(word) ||
        /^(?:[dfgklmnprstxy]|ly|ed|ing|ings|tion|tions|ments?|ness|able|ably|fully|ically|ously|tly|tings?|ficant(?:ly)?)$/u.test(right) && left.length >= 2) return ''
  }
  return ' '
}

const tokens = /(?<!\\)\$\$[\s\S]+?\$\$|\\\[[\s\S]+?\\\]|\\\([\s\S]+?\\\)|(?<![\\$])\$(?!\$)(?:\\\$|[^$]){1,4096}?\$(?!\$)|(?:<|&lt;)\s*\/?(?:sup|sub|em|strong|b|i|u|br)\s*\/?\s*(?:>|&gt;)|&(?:[a-z]{2,12}|#\d{1,7}|#x[\da-f]{1,6});|\r?\n(?:[ \t]*\r?\n)*[ \t]*/giu
type Tag = 'sup'|'sub'|'em'|'strong'|'b'|'i'|'u'

interface Props {
  text: string
  marks?: ReadingAnchor[]
  edit?: (id:string)=>void
  caption?: boolean
}

export function ReadingInline({text, marks = [], edit, caption = false}: Props) {
  const nodes: ReactNode[] = []
  const tags: Tag[] = []
  const cuts = [...new Set(marks.flatMap(m=>[m.locator.charStart,m.locator.charEnd]))].sort((a,b)=>a-b)

  function append(start:number, end:number, replacement?:ReactNode) {
    if (end <= start || replacement === '') return
    const mark = marks.find(m=>m.locator.charStart < end && m.locator.charEnd > start)
    let child = replacement ?? text.slice(start,end)
    for (let i=tags.length-1;i>=0;i--) {
      const TagName = tags[i]!
      child = <TagName>{child}</TagName>
    }
    if (mark) {
      child = <mark style={{backgroundColor:mark.color ?? '#ffcf397d'}}
        onClick={()=>{if (window.getSelection()?.isCollapsed) edit?.(mark.id)}}>{child}</mark>
    }
    nodes.push(<span key={start} data-from={start} data-to={end} data-atomic={replacement === undefined ? undefined : ''}>{child}</span>)
  }

  function plain(start:number,end:number) {
    for (const cut of cuts) {
      if (cut <= start) continue
      if (cut >= end) break
      append(start,cut)
      start = cut
    }
    append(start,end)
  }

  let cursor = 0
  for (const match of text.matchAll(tokens)) {
    const raw = match[0]
    const pos = match.index
    plain(cursor,pos)
    cursor = pos + raw.length
    if (raw.startsWith('<') || raw.startsWith('&lt;') && raw.endsWith('&gt;')) {
      const tag = raw.match(/sup|sub|em|strong|br|b|i|u/iu)?.[0].toLowerCase()
      if (tag === 'br') append(pos,cursor,<br />)
      else if (tag && raw.includes('/')) {
        const index = tags.lastIndexOf(tag as Tag)
        if (index >= 0) tags.splice(index,1)
      } else if (tag && tags.length < 8) tags.push(tag as Tag)
    } else if (raw.startsWith('&')) {
      append(pos,cursor,entity(raw))
    } else if (/^[\r\n]/u.test(raw)) {
      const separator = lineBreak(text,pos,cursor,caption)
      append(pos,cursor,separator === '\n' ? <br /> : separator)
    } else if (/^\$\d[\d.,]*\s+[^\\^_]+\$/u.test(raw) && /^\d/.test(text[cursor] ?? '')) {
      plain(pos,cursor)
    } else {
      append(pos,cursor,<Formula text={raw} display={raw.startsWith('$$') || raw.startsWith('\\[')} />)
    }
  }
  plain(cursor,text.length)
  return <>{nodes}</>
}
