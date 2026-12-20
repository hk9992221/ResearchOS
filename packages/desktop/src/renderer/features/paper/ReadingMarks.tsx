import { useState } from 'react'
import type { PaperAnnotation, ReadingAnchor } from '@researchos/shared'
import { iconFor } from '../../app/icons'
import { Banner, Button, Modal } from '../../design/components'
import { useT } from '../../i18n'
import { ReadingInline } from './ReadingInline'
import type { TextSelection } from './ReadingText'
import type { PdfSelection } from './pdf/PdfCanvas'
import styles from './paper.module.css'

export const defaultInk = '#ffcf397d'
const colors = { yellow: defaultInk, green: '#5bd6aa70', blue: '#72b6ff75', rose: '#ff819679' }

export type MarkTarget =
  | { kind: 'pdf'; range: PdfSelection; saved?: PaperAnnotation }
  | { kind: 'text'; range: TextSelection; saved?: ReadingAnchor }

export function Colors({color,disabled,onChoose}: {
  color?:string | null; disabled:boolean; onChoose:(color:string)=>void
}) {
  const t = useT()
  return <div role="group" className={styles.inks} aria-label={t('pages.pdf.mark_color')}>
    {Object.entries(colors).map(([name,value])=>
      <button key={name} type="button" title={t('pages.pdf.mark_' + name)}
        aria-label={t('pages.pdf.mark_' + name)} disabled={disabled}
        aria-pressed={(color ?? defaultInk)===value}
        style={{backgroundColor:value.slice(0,7)}} onClick={()=>onChoose(value)} />
    )}
  </div>
}

export function SelectionActions({target,busy,readOnly,onHighlight,onNote,onRemove}: {
  target:MarkTarget; busy:boolean; readOnly:boolean
  onHighlight:(color:string)=>void; onNote:()=>void; onRemove:()=>void
}) {
  const t = useT()
  const disabled = readOnly || busy || target.range.quote.length > 20000
  return <>
    <span className={styles.selectionQuote} title={target.range.quote}>
      {target.range.quote.length > 20000 ? t('pages.pdf.mark_limit') : target.kind === 'text' ? <ReadingInline text={target.range.quote} /> : target.range.quote}
    </span>
    <Colors disabled={disabled} color={target.saved?.color} onChoose={onHighlight}/>
    <Button variant="secondary" size="sm" disabled={disabled}
      onClick={()=>target.saved ? onRemove() : onHighlight(defaultInk)}>
      {t(target.saved ? 'pages.pdf.remove_highlight' : 'pages.pdf.create_highlight')}
    </Button>
    <Button variant="secondary" icon={iconFor('note')} size="sm" disabled={disabled} onClick={onNote}>
      {t(target.saved?.comment ? 'pages.pdf.sticky_edit' : 'pages.pdf.sticky_add')}
    </Button>
  </>
}

export function MarkEditor({target,readOnly,onClose,onSave}: {
  target:MarkTarget; readOnly:boolean; onClose:()=>void
  onSave:(comment:string,color:string)=>Promise<void>
}) {
  const t = useT()
  const [comment,setComment] = useState(target.saved?.comment ?? '')
  const [color,setColor] = useState(target.saved?.color || defaultInk)
  const [busy,setBusy] = useState(false)
  const [error,setError] = useState('')
  const point = !target.range.quote
  async function save(value:string) {
    if (busy || readOnly || (point && !value)) return
    setBusy(true)
    setError('')
    try {
      await onSave(value,color)
      onClose()
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
      setBusy(false)
    }
  }
  return <Modal open width={440} title={t('pages.pdf.sticky_title')} onClose={()=>{if (!busy) onClose()}}
    footer={<>
      {target.saved?.comment && !point && !readOnly &&
        <Button variant="ghost" disabled={busy} onClick={()=>void save('')}>{t('pages.pdf.sticky_clear')}</Button>}
      <Button disabled={busy} onClick={onClose}>
        {t(readOnly ? 'pages.literature.btn_close' : 'pages.pdf.btn_cancel')}
      </Button>
      {!readOnly && <Button variant="primary" disabled={busy || !comment.trim()}
        onClick={()=>void save(comment.trim())}>{t('pages.pdf.sticky_save')}</Button>}
    </>}>
    <div className={styles.memo}>
      {!point && <blockquote style={{borderColor:color}}>{target.kind === 'text' ? <ReadingInline text={target.range.quote} /> : target.range.quote}</blockquote>}
      <textarea autoFocus rows={5} aria-label={t('pages.pdf.sticky_title')}
        value={comment} maxLength={4000} readOnly={readOnly}
        onKeyDown={e=>{
          if (e.key==='Enter' && (e.ctrlKey || e.metaKey) && comment.trim() && !e.nativeEvent.isComposing) {
            e.preventDefault()
            void save(comment.trim())
          }
        }}
        onChange={e=>setComment(e.target.value)}/>
      {!readOnly && <Colors disabled={busy} color={color} onChoose={setColor}/>}
      {error && <Banner tone="danger">{error}</Banner>}
    </div>
  </Modal>
}
