/**
 * pdf.js canvas + text layer for one page. The component owns document loading,
 * fit-width/fit-page scaling and selection geometry; it renders highlight
 * rects normalized to the page box so zooming never moves a saved highlight.
 * The PDF URL is the imported copy's file URL.
 */

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties } from 'react'
import {
  GlobalWorkerOptions,
  TextLayer,
  getDocument,
  type PDFDocumentProxy,
  type PDFPageProxy
} from 'pdfjs-dist'
import workerUrl from 'pdfjs-dist/build/pdf.worker.min.mjs?url'

import type { PaperAnnotation, Rect } from '@researchos/shared'

import { StickyNote } from 'lucide-react'
import { useT } from '../../../i18n'
import { defaultInk } from '../ReadingMarks'
import { PdfFind, type PageSearch } from './PdfFind'
import { DocumentTextCache } from './document-find'
import styles from '../paper.module.css'

GlobalWorkerOptions.workerSrc = workerUrl

export interface PdfSelection {
  readonly pageNo: number
  readonly rects: Rect[]
  readonly quote: string
}

export type PdfFit = 'none' | 'width' | 'page'

export interface PdfCanvasProps {
  readonly url: string
  readonly documentVersion: string
  readonly fileHash?: string | null
  readonly pageNo: number
  readonly zoom: number
  readonly fit: PdfFit
  readonly annotations: readonly PaperAnnotation[]
  readonly onEdit?: (item:PaperAnnotation) => void
  readonly onPlace?: (point:PdfSelection) => void
  readonly focusY?: number
  readonly focusAnnotation: { id: string } | null
  readonly search: PageSearch | null
  readonly onSearchChange: (search: PageSearch | null) => void
  readonly onSearchJump: (page: number) => void
  readonly onCloseSearch: () => void
  readonly onPageText?: (page: number, text: string) => void
  readonly onPageCount: (count: number) => void
  readonly onScale: (scale: number) => void
  readonly onSelection: (selection: PdfSelection | null) => void
  readonly onError: (message: string) => void
  readonly onRendering: (rendering: boolean) => void
}

function clamp01(value: number): number {
  return Math.min(1, Math.max(0, value))
}

function isCancelled(error: unknown): boolean {
  if (typeof error !== 'object' || error === null || !('name' in error)) return false
  return error.name === 'RenderingCancelledException' || error.name === 'AbortException'
}

export default function PdfCanvas({
  url,
  documentVersion,
  fileHash,
  pageNo,
  zoom,
  fit,
  annotations,
  onPlace,
  onEdit,
  focusAnnotation,
  focusY,
  search,
  onSearchChange,
  onSearchJump,
  onCloseSearch,
  onPageCount,
  onPageText,
  onScale,
  onSelection,
  onError,
  onRendering
}: PdfCanvasProps): JSX.Element {
  const containerRef = useRef<HTMLDivElement>(null)
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const textLayerRef = useRef<HTMLDivElement>(null)
  const pageFrameRef = useRef<HTMLDivElement>(null)
  const versionRef = useRef(0)
  const [doc, setDoc] = useState<PDFDocumentProxy | null>(null)
  const textCache = useMemo(() => doc ? new DocumentTextCache(doc, documentVersion) : null, [doc, documentVersion])
  const [page, setPage] = useState<{ data: PDFPageProxy; number: number } | null>(null)
  const [readyPage, setReadyPage] = useState<{ number: number; element: HTMLElement } | null>(null)
  const [container, setContainer] = useState({ width: 0, height: 0 })
  const [display, setDisplay] = useState({ width: 0, height: 0 })
  const [scale, setScale] = useState(1)
  const [exactRects, setExactRects] = useState<ReadonlyMap<string, Rect[]>>(new Map())

  useEffect(() => {
    let cancelled = false
    setDoc(null)
    setPage(null)
    setReadyPage(null)
    const task = getDocument({
      url,
      // pdf.js 6 ships its JBIG2/OpenJPEG decoders and CMaps as separate static
      // files (served/copied by the pdfjsAssets Vite plugin). Both URLs must end
      // with "/" because pdf.js appends the file name verbatim.
      wasmUrl: new URL('pdfjs/wasm/', document.baseURI).href,
      cMapUrl: new URL('pdfjs/cmaps/', document.baseURI).href,
      cMapPacked: true
    })
    task.promise
      .then((loaded) => {
        if (cancelled) return
        setDoc(loaded)
        onPageCount(loaded.numPages)
      })
      .catch((cause: unknown) => {
        if (!cancelled) onError(cause instanceof Error ? cause.message : String(cause))
      })
    return () => {
      cancelled = true
      void task.destroy()
    }
  }, [url, onPageCount, onError])

  useEffect(() => {
    const element = containerRef.current
    if (element === null) return
    const measure = (): void => {
      setContainer({
        width: element.clientWidth || 800,
        height: element.clientHeight || 600
      })
    }
    measure()
    if (typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(measure)
    observer.observe(element)
    return () => observer.disconnect()
  }, [])

  useEffect(() => {
    const element = containerRef.current
    if (element === null) return
    element.scrollTop = 0
    element.scrollLeft = 0
  }, [pageNo])

  useEffect(() => {
    if (doc === null) return
    let cancelled = false
    onRendering(true)
    doc
      .getPage(pageNo)
      .then((loaded) => {
        if (!cancelled) setPage({ data: loaded, number: pageNo })
      })
      .catch((cause: unknown) => {
        if (!cancelled && !isCancelled(cause)) {
          onError(cause instanceof Error ? cause.message : String(cause))
        }
      })
    return () => {
      cancelled = true
    }
  }, [doc, pageNo, onError, onRendering])

  useEffect(() => {
    if (page === null || page.number !== pageNo) return
    const version = ++versionRef.current
    let cancelled = false
    setReadyPage(null)
    const base = page.data.getViewport({ scale: 1 })
    let scale = zoom
    if (fit === 'width' && base.width > 0) {
      scale = Math.max(0.25, (container.width - 48) / base.width)
    } else if (fit === 'page' && base.width > 0 && base.height > 0) {
      scale = Math.max(
        0.25,
        Math.min((container.width - 48) / base.width, (container.height - 48) / base.height)
      )
    }
    scale = Math.min(4, scale)
    setScale(scale)
    onScale(scale)
    const viewport = page.data.getViewport({ scale })
    const canvas = canvasRef.current
    const textLayer = textLayerRef.current
    if (canvas === null || textLayer === null) {
      return () => {
        versionRef.current += 1
      }
    }
    const ratio = window.devicePixelRatio || 1
    canvas.width = Math.floor(viewport.width * ratio)
    canvas.height = Math.floor(viewport.height * ratio)
    canvas.style.width = `${Math.floor(viewport.width)}px`
    canvas.style.height = `${Math.floor(viewport.height)}px`
    setDisplay({ width: Math.floor(viewport.width), height: Math.floor(viewport.height) })
    const context = canvas.getContext('2d')
    if (context === null) {
      onError('canvas context unavailable')
      return () => {
        versionRef.current += 1
      }
    }
    onRendering(true)
    let layer: TextLayer | null = null
    const renderTask = page.data.render({
      canvasContext: context,
      canvas,
      viewport,
      transform: ratio === 1 ? undefined : [ratio, 0, 0, ratio, 0, 0]
    })
    renderTask.promise
      .then(async () => {
        if (cancelled || version !== versionRef.current) return
        textLayer.replaceChildren()
        layer = new TextLayer({
          textContentSource: page.data.streamTextContent(),
          container: textLayer,
          viewport
        })
        await layer.render()
        if (!cancelled && version === versionRef.current) {
          setReadyPage({ number: page.number, element: textLayer })
        }
      })
      .catch((cause: unknown) => {
        if (!isCancelled(cause) && !cancelled) {
          onError(cause instanceof Error ? cause.message : String(cause))
        }
      })
      .finally(() => {
        if (!cancelled) onRendering(false)
      })
    return () => {
      cancelled = true
      versionRef.current += 1
      renderTask.cancel()
      layer?.cancel?.()
    }
  }, [page, pageNo, zoom, fit, container.width, container.height, onError, onRendering, onScale])

  useEffect(() => {
    if (readyPage?.number !== pageNo || !onPageText) return
    const text = Array.from(readyPage.element.querySelectorAll('span:not(:has(span))'))
      .map((span) => span.textContent)
      .join(' ')
      .replace(/\s+/gu, ' ')
      .trim()
    onPageText(pageNo, text.slice(0, 32000))
  }, [pageNo, readyPage, onPageText])

  // CLI highlights use the same page code-point offsets as Find in PDF.
  // Derive their exact geometry from the rendered text nodes on every zoom.
  useLayoutEffect(() => {
    const frame = pageFrameRef.current
    const next = new Map<string, Rect[]>()
    if (!frame || readyPage?.number !== pageNo || !fileHash) {
      setExactRects(next)
      return
    }
    const bounds = frame.getBoundingClientRect()
    if (!bounds.width || !bounds.height) {
      setExactRects(next)
      return
    }
    const walker = document.createTreeWalker(readyPage.element, NodeFilter.SHOW_TEXT)
    const nodes: Array<{ node: Text; start: number; end: number; characters: string[] }> = []
    let offset = 0
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      const characters = Array.from(node.textContent ?? '')
      nodes.push({ node: node as Text, start: offset, end: offset + characters.length, characters })
      offset += characters.length
    }
    for (const annotation of annotations) {
      const locator = annotation.locator
      if (!locator || locator.fileHash !== fileHash || locator.charStart === undefined || locator.charEnd === undefined) continue
      const start = locator.charStart
      const end = locator.charEnd
      const quote = nodes.flatMap(({ start: from, end: to, characters }) =>
        to > start && from < end ? characters.slice(Math.max(0, start - from), Math.min(to, end) - from) : []).join('')
      if (quote !== annotation.quote) continue
      const rects: Rect[] = []
      for (const { node, start: from, end: to, characters } of nodes) {
        if (to <= start || from >= end) continue
        const range = document.createRange()
        range.setStart(node, characters.slice(0, Math.max(0, start - from)).join('').length)
        range.setEnd(node, characters.slice(0, Math.min(to, end) - from).join('').length)
        for (const rect of Array.from(range.getClientRects())) {
          if (rect.width <= 0 || rect.height <= 0) continue
          rects.push({ x: clamp01((rect.left - bounds.left) / bounds.width), y: clamp01((rect.top - bounds.top) / bounds.height),
            width: clamp01(rect.width / bounds.width), height: clamp01(rect.height / bounds.height) })
        }
      }
      next.set(annotation.id, rects)
    }
    setExactRects(next)
  }, [annotations, fileHash, pageNo, readyPage, display.width, display.height])

  useEffect(() => {
    if (focusY === undefined || focusAnnotation || readyPage?.number !== pageNo) return
    const host = containerRef.current
    const frame = pageFrameRef.current
    if (!host || !frame) return
    const pageBounds = frame.getBoundingClientRect()
    host.scrollTop += pageBounds.top + pageBounds.height * focusY - host.getBoundingClientRect().top - host.clientHeight * 0.18
  }, [readyPage, pageNo, focusY, focusAnnotation])

  useLayoutEffect(() => {
    if (focusAnnotation === null || readyPage?.number !== pageNo) return
    const frame = pageFrameRef.current
    if (frame === null) return
    const parts = Array.from(frame.querySelectorAll<HTMLElement>('[data-annotation-id]'))
      .filter((element) => element.dataset.annotationId === focusAnnotation.id)
    if (parts.length === 0) return
    parts[0]?.scrollIntoView?.({ block: 'center', inline: 'center' })
    const flash = styles.highlightFlash ?? 'highlight-flash'
    parts.forEach((part) => part.classList.add(flash))
    const clear = (): void => parts.forEach((part) => part.classList.remove(flash))
    const timer = window.setTimeout(clear, 1200)
    return () => {
      window.clearTimeout(timer)
      clear()
    }
  }, [focusAnnotation, annotations, pageNo, readyPage, exactRects])

  const t = useT()
  const captureSelection = useCallback((): void => {
    if (onPlace) return
    const frame = pageFrameRef.current
    if (frame === null || readyPage?.number !== pageNo) return
    const selection = window.getSelection()
    if (selection === null || selection.rangeCount === 0) {
      onSelection(null)
      return
    }
    const quote = selection.toString().replace(/\s+/gu, ' ').trim()
    if (quote === '') {
      onSelection(null)
      return
    }
    const range = selection.getRangeAt(0)
    if (!frame.contains(range.commonAncestorContainer)) {
      onSelection(null)
      return
    }
    const pageRect = frame.getBoundingClientRect()
    const width = pageRect.width > 0 ? pageRect.width : display.width
    const height = pageRect.height > 0 ? pageRect.height : display.height
    if (width <= 0 || height <= 0) return
    const rects: Rect[] = []
    for (const rect of Array.from(range.getClientRects())) {
      if (rect.width < 1 || rect.height < 1) continue
      rects.push({
        x: clamp01((rect.left - pageRect.left) / width),
        y: clamp01((rect.top - pageRect.top) / height),
        width: clamp01(rect.width / width),
        height: clamp01(rect.height / height)
      })
    }
    if (rects.length === 0) {
      onSelection(null)
      return
    }
    onSelection({ pageNo, rects, quote })
  }, [display.height, display.width, onSelection, onPlace, pageNo, readyPage])

  const pageStyle: CSSProperties | undefined =
    display.width === 0
      ? undefined
      : ({
          width: display.width,
          height: display.height,
          '--scale-factor': String(scale),
          '--total-scale-factor': String(scale),
          '--scale-round-x': '1px',
          '--scale-round-y': '1px',
          '--user-unit': '1'
        } as CSSProperties)

  return (
    <>
    {search !== null && (
      <PdfFind
        search={search}
        cache={textCache}
        pageNo={pageNo}
        onJump={onSearchJump}
        onClose={onCloseSearch}
        onChange={onSearchChange}
        layer={readyPage?.number === pageNo ? readyPage : null}
      />
    )}
    <div data-pdf-scroll ref={containerRef} className={styles.canvasArea} onMouseUp={captureSelection} onKeyUp={captureSelection}>
      {page !== null && (
        <div data-pdf-frame ref={pageFrameRef} className={styles.pageFrame} style={pageStyle}
          data-placing={!!onPlace}
          onClick={event=>{
            if (!onPlace || readyPage?.number!==pageNo) return
            const box = event.currentTarget.getBoundingClientRect()
            if (!box.width || !box.height) return
            const x = clamp01((event.clientX-box.left)/box.width)
            const y = clamp01((event.clientY-box.top)/box.height)
            onPlace({pageNo,quote:'',rects:[{x,y,width:0,height:0}]})
          }}>
          <canvas ref={canvasRef} className={styles.pageCanvas} />
          <div className={styles.highlightLayer} aria-hidden="true">
            {annotations.map((annotation) => (
              <div key={annotation.id}>
                {(annotation.locator?.fileHash ? exactRects.get(annotation.id) ?? [] : annotation.rects).map((rect, index) => (
                  <span
                    key={`${annotation.id}-${index}`}
                    data-annotation-id={annotation.id}
                    className={styles.highlight}
                    style={{
                      left: `${rect.x * 100}%`,
                      top: `${rect.y * 100}%`,
                      width: `${rect.width * 100}%`,
                      height: `${rect.height * 100}%`,
                      backgroundColor: annotation.color ?? defaultInk
                    }}
                  />
                ))}
              </div>
            ))}
          </div>
          <div ref={textLayerRef} className={styles.textLayer} />
          {annotations.map(item=>{
            const rect = (item.locator?.fileHash ? exactRects.get(item.id) : item.rects)?.[0]
            if (!onEdit || !item.comment || !rect) return null
            const x = item.quote ? rect.x + rect.width : rect.x
            return <button type="button" key={item.id} title={item.comment}
              aria-label={t('pages.pdf.sticky_read')+' · '+item.comment} className={styles.pin}
              style={{left:'clamp(0px, '+x*100+'%, 100% - 22px)', top:'clamp(0px, '+rect.y*100+'%, 100% - 22px)',
                backgroundColor:item.color || defaultInk}}
              onClick={e=>{e.stopPropagation();onEdit(item)}}><StickyNote size={15}/></button>
          })}
        </div>
      )}
    </div>
    </>
  )
}