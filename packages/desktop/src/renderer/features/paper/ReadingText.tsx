import katex from 'katex'
import 'katex/dist/katex.min.css'
import { useLayoutEffect, useMemo, useRef } from 'react'
import type { ReadingAnchor, ReadingLocation } from '@researchos/shared'
import { StickyNote } from 'lucide-react'
import { defaultInk } from './ReadingMarks'
import { Banner, Skeleton } from '../../design/components'
import { useT } from '../../i18n'
import { readStorage, writeStorage } from '../../lib/storage'
import type { Edition } from './useEdition'
import styles from './ReadingText.module.css'

export interface TextSelection { locator: ReadingLocation; quote: string }

function boundary(node: Node, offset: number) {
  const element = (node instanceof Element ? node : node.parentElement)?.closest<HTMLElement>('[data-quote]')
  if (!element) return
  const range = document.createRange()
  range.selectNodeContents(element)
  range.setEnd(node, offset)
  return { element, offset: range.toString().length }
}

// Split only at annotation boundaries. Nested marks must never duplicate
// text nodes or change the UTF-16 offsets used by browser selections.
function highlight(text: string, marks: ReadingAnchor[], language: string, edit: (id:string)=>void) {
  const ranges = marks.filter(m => m.locator.language === language)
  if (!ranges.length) return text
  const cuts = new Set([0,text.length])
  for (const {locator} of ranges) {
    cuts.add(locator.charStart)
    cuts.add(locator.charEnd)
  }
  const ordered = Array.from(cuts).sort((a,b)=>a-b)
  return ordered.slice(1).map((end,i)=>{
    const start = ordered[i]!
    const marked = ranges.find(m=>m.locator.charStart<=start && m.locator.charEnd>=end)
    const value = text.slice(start,end)
    if (!marked) return value
    return <mark key={start} style={{backgroundColor:marked.color ?? defaultInk}}
      onClick={()=>{if (window.getSelection()?.isCollapsed) edit(marked.id)}}>{value}</mark>
  })
}

function Formula({text}: {text:string}) {
  const el = useRef<HTMLDivElement>(null)
  useLayoutEffect(()=>{
    const host = el.current
    if (!host) return
    const expression = text.trim().replace(/^\$\$|\$\$$|^\\\[|\\\]$/gu,'')
    try {
      katex.render(expression,host,{displayMode:true,trust:false,throwOnError:true,
        maxSize:12,maxExpand:1000,strict:'ignore'})
    } catch { host.textContent = text }
  },[text])
  return <div ref={el} aria-label={text} />
}

function Table({text}:{text:string}) {
  const lines = text.split('\n')
  const first = lines.findIndex(row=>row.includes('\t'))
  if (first < 0) return <p>{text}</p>
  return <table>
    {first > 0 && <caption>{lines.slice(0,first).join(' ')}</caption>}
    <tbody>{lines.slice(first).map((line,i)=>
      <tr key={i}>{line.split('\t').map((cell,j)=><td key={j}>{cell}</td>)}</tr>)}</tbody>
  </table>
}

export function ReadingText({ edition, page, storageKey, focus, onBlock, onSelect, onEdit }: {
  edition: Edition
  page?: number
  storageKey: string
  focus: string
  onBlock: (id: string) => void
  onSelect: (selection: TextSelection | null) => void
  onEdit: (anchor: ReadingAnchor) => void
}) {
  const t = useT()
  const root = useRef<HTMLDivElement>(null)
  const jumped = useRef<number | null>(null)
  const { mode, doc, translation, reading, anchor } = edition
  const view = reading.data
  const translated = useMemo(() => new Map(view?.translation?.entries.filter(e => e.status === 'done')
    .map(e => [e.blockId, e.text])), [view])
  const key = storageKey + ':reading:' + doc?.revisionId
  const marks = useMemo(()=>{
    const byBlock = new Map<string, ReadingAnchor[]>()
    if (!view) return byBlock
    const blocks = view.document.blocks
    const positions = new Map(blocks.map((b,index)=>[b.id,index]))
    for (const a of edition.anchors) {
      const loc = a.locator
      if (a.hidden || loc.documentId !== doc?.revisionId || (loc.language !== 'source' && loc.translationId !== translation?.revisionId)) continue
      const start = positions.get(loc.blockId)
      const end = loc.endBlockId ? positions.get(loc.endBlockId) : start
      if (start === undefined || end === undefined) continue
      for (let i=start;i<=end;i++) {
        const block = blocks[i]!
        const length = loc.language === 'source' ? block.text.length : translated.get(block.id)?.length
        if (!length) continue
        const part = {...loc,endBlockId:undefined,charStart:i===start ? loc.charStart : 0,charEnd:i===end ? loc.charEnd : length}
        const group = byBlock.get(block.id) ?? []
        group.push({...a,locator:part})
        byBlock.set(block.id,group)
      }
    }
    return byBlock
  },[view,doc,translation,translated,edition.anchors])
  const byId = useMemo(()=>new Map(edition.anchors.map(a=>[a.id,a])),[edition.anchors])
  function edit(id:string) {
    const anchor = byId.get(id)
    if (anchor) onEdit(anchor)
  }
  const blockTarget = edition.block
  useLayoutEffect(() => {
    if (!view || !root.current) return
    const blocks = view.document.blocks
    const candidates = page ? blocks.flatMap(b=>b.regions.filter(r=>r.pageNo===page).map(r=>({id:b.id,rect:r.rect}))) : []
    const y = edition.vertical
    if (y !== undefined) candidates.sort((a,b)=>Math.abs((a.rect?.y ?? 0)-y) - Math.abs((b.rect?.y ?? 0)-y))
    const wanted = blockTarget || candidates[0]?.id || readStorage(key)
    const initial = blocks.some(b=>b.id===wanted) ? wanted : blocks[0]?.id
    const el = Array.from(root.current.children).find(node => (node as HTMLElement).dataset.block === initial)
    if (el instanceof HTMLElement) {
      const host = root.current
      host.scrollTop = Math.max(0,el.offsetTop - host.clientHeight * 0.24)
      jumped.current = host.scrollTop
    }
    if (initial) onBlock(initial)
  }, [view, mode, blockTarget, key, page, onBlock, anchor?.id,edition.vertical])

  if (reading.isError || !doc) return <Banner tone="warning">{anchor?.quote || reading.error?.message || t('pages.pdf.location_expired')}</Banner>
  if (!view) return <Skeleton rows={10} />
  if (blockTarget && !view.document.blocks.some(b=>b.id === blockTarget)) {
    return <Banner tone="warning">{anchor?.quote || t('pages.pdf.location_expired')}</Banner>
  }

  const select = () => {
    const selection = window.getSelection()
    if (!selection || selection.isCollapsed || !selection.rangeCount) return onSelect(null)
    const range = selection.getRangeAt(0)
    const start = boundary(range.startContainer, range.startOffset)
    const end = boundary(range.endContainer, range.endOffset)
    if (!start || !end || !root.current?.contains(start.element) || !root.current.contains(end.element) ||
      start.element.dataset.quote !== end.element.dataset.quote) return onSelect(null)
    const language = start.element.dataset.quote === 'source' ? 'source' : 'zh-CN'
    const elements = Array.from(root.current.querySelectorAll<HTMLElement>('[data-quote="' + language + '"]'))
    const chosen = elements.slice(elements.indexOf(start.element), elements.indexOf(end.element) + 1)
    const quote = chosen.map(({ textContent }, i) => (textContent ?? '').slice(i === 0 ? start.offset : 0,
      i === chosen.length - 1 ? end.offset : undefined)).join('\n')
    const blockId = start.element.closest<HTMLElement>('[data-block]')?.dataset.block
    if (!quote.trim() || !blockId) return onSelect(null)
    onSelect({ quote, locator: { documentId: doc.revisionId, blockId, language,
      ...(language === 'zh-CN' ? { translationId: translation?.revisionId } : {}),
      ...(chosen.length > 1 ? { endBlockId: end.element.closest<HTMLElement>('[data-block]')?.dataset.block } : {}),
      charStart: start.offset, charEnd: end.offset } })
    onBlock(blockId)
  }
  return <div ref={root} className={styles.scroll} onMouseUp={select} onKeyUp={select} onScroll={event => {
    const host = event.currentTarget
    if (jumped.current !== null && Math.abs(jumped.current-host.scrollTop)<1) return
    jumped.current = null
    const pos = host.scrollTop + host.clientHeight * 0.24 + 1
    let lo = 0, hi = host.children.length
    while (lo < hi) {
      const mid = (lo + hi) >> 1
      if ((host.children[mid] as HTMLElement).offsetTop <= pos) lo = mid + 1
      else hi = mid
    }
    const id = (host.children[Math.max(0,lo-1)] as HTMLElement | undefined)?.dataset.block
    if (id && id !== focus) { onBlock(id); writeStorage(key, id) }
  }}>
    {view.document.blocks.map(b => {
      const zh = translated.get(b.id)
      const group = marks.get(b.id) ?? []
      function paragraph(value: string, language: 'source'|'zh-CN') {
        const notes = group.filter(item=>item.comment && item.locator.language===language &&
          byId.get(item.id)?.locator.blockId===b.id)
        return <div data-language={language}>
          {notes.length>0 && <div className={styles.notes}>
            {notes.map(note=><button key={note.id} type="button" title={note.comment}
              aria-label={t('pages.pdf.sticky_read') + ' · ' + note.comment}
              style={{backgroundColor:note.color ?? defaultInk}}
              onClick={()=>edit(note.id)}><StickyNote size={15}/></button>)}
          </div>}
          <p lang={language==='zh-CN' ? language : undefined} data-quote={language}>
            {highlight(value,group,language,edit)}
          </p>
        </div>
      }
      return <section key={b.id} data-block={b.id} data-kind={b.kind}
        className={b.id === blockTarget ? styles.active : undefined}>
        {b.image && <img src={b.image} alt={b.text} loading="lazy" />}
        {b.kind === 'formula' ? <Formula text={b.text} /> : b.kind === 'table' ? <Table text={b.text} /> :
          b.text && (mode !== 'zh' || !zh) && paragraph(b.text,'source')}
        {zh && mode !== 'original' && paragraph(zh,'zh-CN')}
      </section>
    })}
  </div>
}
