import { HTML_PREFIX, changeText, pageParts, type PagePart } from '@researchos/shared'

export const shell =
  '<!doctype html><html><head><meta charset="utf-8">' +
  '<meta http-equiv="Content-Security-Policy" content="' +
  "default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; img-src data:; " +
  "form-action 'none'; connect-src 'none'; base-uri 'none'; object-src 'none'; frame-src 'none'" +
  '"></head><body></body></html>'

const elements = new Set(
  (
    'article aside address nav header footer section main div span figure figcaption h1 h2 h3 h4 h5 h6 ' +
    'p ol ul li dl dt dd blockquote pre code kbd samp var strong b i em s u del ins q cite small sub sup ' +
    'abbr bdi bdo time mark ruby rt rp wbr br hr img table caption colgroup col thead tbody tfoot tr th td ' +
    'a details summary center font big strike tt progress meter'
  ).split(' ')
)
const empty = new Set(['wbr', 'br', 'hr', 'img', 'col'])
const safeAttr =
  /^(class|id|title|lang|dir|alt|width|height|colspan|rowspan|align|valign|border|cellpadding|cellspacing|scope|start|value|open|reversed|hidden|color|bgcolor|size|face|type|role|aria-[\w-]+|data-[\w-]+)$/
const raster = /^data:image\/(png|jpeg|gif|webp);base64,[a-z0-9+/=\s]+$/i
const dependencies = /@import\b|(?:url|image-set)\s*\(/i

interface Hooks {
  onEditingChange?: (active: boolean) => void
  onChange?: (body: string) => void
  onSave?: () => void
  onOpenReference?: (href: string) => void
  image?: (path: string, signal: AbortSignal) => Promise<string | null>
  query?: string
  onWarning?: () => void
}

// Parse attributes inside an inert template. Only individually approved
// attributes can reach a live element. The input never becomes srcdoc.
function attributes(token: PagePart): Element | null {
  const template = document.createElement('template')
  template.innerHTML = token.text.replace(/^<[\w:-]+/, '<div')
  return template.content.firstElementChild
}

export function paintPage(doc: Document, source: string, hooks: Hooks) {
  const parts = pageParts(source)
  const mapping = new WeakMap<Text, PagePart>()
  const links = new WeakMap<Element, string>()
  const abort = new AbortController()
  let warnings = 0
  let firstMatch: Element | undefined
  let finish: ((commit: boolean) => void) | undefined
  const missingImage = () => {
    if (!abort.signal.aborted) hooks.onWarning?.()
  }
  const root = doc.documentElement
  const body = doc.body
  for (const el of [body, root]) for (const attr of Array.from(el.attributes)) el.removeAttribute(attr.name)
  body.replaceChildren()
  doc.head.querySelectorAll('style').forEach((s) => s.remove())
  const style = (text: string, media?: string) => {
    const node = doc.createElement('style')
    if (media) node.media = media
    node.textContent = text
    doc.head.append(node)
  }
  style(
    'body{font:16px/1.55 system-ui,sans-serif;margin:18px;overflow-wrap:anywhere}img{max-width:100%}table{border-collapse:collapse}'
  )
  const stack: HTMLElement[] = [body]
  const query = hooks.query?.toLowerCase()
  for (const part of parts) {
    const parent = stack[stack.length - 1]!
    const { tag, text } = part
    if (part.kind === 'blocked') {
      warnings++
      continue
    }
    if (part.kind === 'style') {
      if (dependencies.test(text)) warnings++
      // A separate CSP denies all fetches, including escaped CSS URLs.
      style(text, part.media)
      continue
    }
    if (part.kind === 'text') {
      const node = doc.createTextNode(text)
      parent.append(node)
      if (text.trim()) mapping.set(node, part)
      if (query && !firstMatch && text.toLowerCase().includes(query)) firstMatch = parent
      continue
    }
    if (['link', 'video', 'audio', 'source', 'embed', 'track'].includes(tag) && !part.closing) {
      warnings++
      continue
    }
    if (part.closing) {
      for (let i = stack.length - 1; i > 0; i--) {
        if (stack[i]!.localName === tag) {
          stack.length = i
          break
        }
      }
      continue
    }
    if (!elements.has(tag) && tag !== 'body' && tag !== 'html') continue
    const el = tag === 'html' ? root : tag === 'body' ? body : doc.createElement(tag)
    const attrs = attributes(part)
    for (const { name, value } of Array.from(attrs?.attributes ?? [])) {
      if (safeAttr.test(name)) el.setAttribute(name, value)
      else if (name === 'style') {
        if (dependencies.test(value)) warnings++
        el.setAttribute('style', value)
      } else if (name === 'href' && tag === 'a' && value.startsWith('ros://') && hooks.onOpenReference) {
        links.set(el, value)
        el.tabIndex = 0
        el.style.cursor = 'pointer'
        el.style.textDecoration = 'underline'
      } else if (name === 'src' && tag === 'img') {
        el.addEventListener('error', missingImage, { once: true })
        if (raster.test(value)) el.setAttribute('src', value)
        else if (hooks.image && /^\.\.\/attachments\/[^/]+\/[^/]+$/.test(value)) {
          void hooks
            .image(value, abort.signal)
            .then((img) => {
              if (!abort.signal.aborted && img && raster.test(img)) el.setAttribute('src', img)
              else missingImage()
            })
            .catch(missingImage)
        } else warnings++
      } else if (/^on|^srcset$/.test(name)) warnings++
    }
    if (el === body || el === root) continue
    parent.append(el)
    if (!empty.has(tag)) {
      if (stack.length >= 256) throw new Error('Page is too deeply nested')
      stack.push(el)
    }
  }

  function click(event: MouseEvent) {
    const target = event.target as Element | null
    if (!target?.closest || finish) return
    const anchor = target.closest('a')
    const href = anchor && links.get(anchor)
    if (href && (event.ctrlKey || event.metaKey || !hooks.onChange)) {
      event.preventDefault()
      hooks.onOpenReference?.(href)
      return
    }
    if (!hooks.onChange || !doc.getSelection()?.isCollapsed) return
    const caret = (
      doc as Document & { caretRangeFromPoint?: (x: number, y: number) => Range | null }
    ).caretRangeFromPoint?.(event.clientX, event.clientY)
    const direct = Array.from(target.childNodes).filter((n) => n.nodeType === 3 && mapping.has(n as Text))
    const node =
      caret?.startContainer.nodeType === 3 && target.contains(caret.startContainer)
        ? (caret.startContainer as Text)
        : direct.length === 1
          ? (direct[0] as Text)
          : undefined
    const part = node && mapping.get(node)
    if (!node || !part) return
    event.preventDefault()
    const field = doc.createElement('span')
    field.setAttribute('contenteditable', 'plaintext-only')
    field.style.cssText =
      'outline:2px solid #3275da!important;outline-offset:2px!important;white-space:pre-wrap!important;cursor:text!important;'
    field.textContent = part.text
    const pos = caret?.startContainer === node ? caret.startOffset : part.text.length
    hooks.onEditingChange?.(true)
    node.replaceWith(field)
    let composing = false
    finish = (commit) => {
      if (!finish) return
      finish = undefined
      const value = field.textContent ?? ''
      field.replaceWith(node)
      if (commit && value !== part.text) hooks.onChange?.(HTML_PREFIX + changeText(source, part, value))
      hooks.onEditingChange?.(false)
    }
    field.addEventListener('compositionstart', () => {
      composing = true
    })
    field.addEventListener('compositionend', () => {
      composing = false
    })
    field.addEventListener('blur', () => finish?.(true), { once: true })
    field.addEventListener('keydown', (event) => {
      if (composing || event.isComposing) return
      if (event.key === 'Enter' || event.key === 'Escape') {
        event.preventDefault()
        finish?.(event.key === 'Enter')
      }
    })
    field.focus()
    doc.getSelection()?.collapse(field.firstChild!, Math.min(pos, part.text.length))
  }
  function keydown(event: KeyboardEvent) {
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's' && !event.isComposing) {
      event.preventDefault()
      finish?.(true)
      requestAnimationFrame(() => hooks.onSave?.())
    }
    if (event.key === 'Enter' && !finish && event.target) {
      const href = links.get(event.target as Element)
      if (href) hooks.onOpenReference?.(href)
    }
  }
  doc.addEventListener('click', click)
  doc.addEventListener('keydown', keydown)
  firstMatch?.scrollIntoView?.({ block: 'center' })
  return {
    warnings,
    commit: () => finish?.(true),
    dispose() {
      finish?.(false)
      abort.abort()
      doc.removeEventListener('click', click)
      doc.removeEventListener('keydown', keydown)
    }
  }
}
