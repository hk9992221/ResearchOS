import { boundary, Formula, ReadingInline } from './ReadingInline'
import { useLayoutEffect, useMemo, useRef, useState } from 'react'
import type { ReadingAnchor, ReadingLocation } from '@researchos/shared'
import { StickyNote, X } from 'lucide-react'
import { defaultInk } from './ReadingMarks'
import { Banner, Skeleton } from '../../design/components'
import { useT } from '../../i18n'
import { readStorage, writeStorage } from '../../lib/storage'
import type { Edition } from './useEdition'
import styles from './ReadingText.module.css'

export interface TextSelection { locator: ReadingLocation; quote: string }

function Illustration({src, caption}: {src:string; caption:string}) {
  const [open,setOpen] = useState(false)
  const dialog = useRef<HTMLDialogElement>(null)
  useLayoutEffect(()=>{if (open) dialog.current?.showModal()},[open])
  const t = useT()
  return <>
    <button type="button" className={styles.picture} aria-label={t('pages.pdf.zoom_in')}
      onClick={() => setOpen(true)}>
      <img src={src} alt={caption} loading="lazy" />
    </button>
    {open && <dialog ref={dialog} onClose={()=>setOpen(false)} className={styles.preview} aria-label={caption || t('pages.pdf.zoom_in')}
      onClick={e => { if (e.target === e.currentTarget) dialog.current?.close() }}>
      <button type="button" aria-label={t('common.close')} onClick={()=>dialog.current?.close()}><X size={19} /></button>
      <img src={src} alt={caption} loading="lazy" onClick={()=>dialog.current?.close()} />
      {caption && <div><ReadingInline text={caption} caption /></div>}
    </dialog>}
  </>
}

function Table({text}:{text:string}) {
  const lines = text.split('\n')
  const first = lines.findIndex(row=>row.includes('\t'))
  if (first < 0) return <p><ReadingInline text={text} /></p>
  return <table>
    {first > 0 && <caption><ReadingInline text={lines.slice(0,first).join(' ')} caption /></caption>}
    <tbody>{lines.slice(first).map((line,i)=>
      <tr key={i}>{line.split('\t').map((cell,j)=><td key={j}><ReadingInline text={cell} /></td>)}</tr>)}</tbody>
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
    const start = boundary(range.startContainer, range.startOffset, false)
    const end = boundary(range.endContainer, range.endOffset, true)
    if (!start || !end || !root.current?.contains(start.element) || !root.current.contains(end.element) ||
      start.element.dataset.quote !== end.element.dataset.quote) return onSelect(null)
    const language = start.element.dataset.quote === 'source' ? 'source' : 'zh-CN'
    const elements = Array.from(root.current.querySelectorAll<HTMLElement>('[data-quote="' + language + '"]'))
    const chosen = elements.slice(elements.indexOf(start.element), elements.indexOf(end.element) + 1)
    const quote = chosen.map((part, i) => {
      const block = view.document.blocks[Number(part.dataset.index)]
      if (!block) return ''
      const source = language === 'source' ? block.text : translated.get(block.id) ?? ''
      return source.slice(i === 0 ? start.offset : 0, i === chosen.length - 1 ? end.offset : undefined)
    }).join('\n')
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
    {view.document.blocks.map((b,index) => {
      const zh = translated.get(b.id)
      const group = marks.get(b.id) ?? []
      const prev = view.document.blocks[index-1]
      const caption = b.kind === 'figure' || b.kind === 'text' &&
        /^(?:图|Fig(?:ure)?\.?)\s*\d/iu.test(b.text) && (prev?.kind === 'figure' || !!prev?.image)
      const continuation = b.kind === 'text' && prev?.kind === 'text' && !caption &&
        /[\p{Script=Han}，、]$/u.test(prev.text.trim()) && /^[\p{Script=Han}0-9]/u.test(b.text.trim())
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
          <p lang={language==='zh-CN' ? language : undefined} data-quote={language} data-index={index}>
            <ReadingInline text={value} marks={group.filter(m=>m.locator.language === language)} edit={edit} caption={caption} />
          </p>
        </div>
      }
      return <section key={b.id} data-block={b.id} data-kind={b.kind} data-level={b.level}
        data-caption={caption || undefined} data-continuation={continuation || undefined}
        className={b.id === blockTarget ? styles.active : undefined}>
        {b.image && <Illustration src={b.image} caption={mode === 'zh' && zh ? zh : b.text} />}
        {b.kind === 'formula' ? <Formula text={b.text} /> : b.kind === 'table' ? <Table text={b.text} /> :
          b.text && (mode !== 'zh' || !zh) && paragraph(b.text,'source')}
        {zh && mode !== 'original' && paragraph(zh,'zh-CN')}
      </section>
    })}
  </div>
}
