import type {
  PaperAnnotation, PaperScope, PluginReaderContext, PluginReaderTarget, ReadingLocation
} from '@researchos/shared'
import { ipc } from '../../lib/ipc'
import type { PaperLocation } from '../../lib/paper-location'
import type { Edition } from './useEdition'
import type { TextSelection } from './ReadingText'

export function readerPayload(input: PaperScope & {
  title:string; archived:boolean; writable:boolean; page:number; pageCount:number
  text:string; quote:string; annotations:PaperAnnotation[]; block:string
  selected:TextSelection | null; edition:Edition
}): PluginReaderContext {
  const { projectId, paperId, title, archived, writable, page, pageCount, edition, selected } = input
  const { mode, revision, doc, translation } = edition
  const shared = { projectId,paperId,title,archived,pageCount,mode,
    capabilities:{ structured:!!doc, anchors:writable && !archived && !!doc } }
  if (mode === 'pdf') return {
    ...shared,page,quote:input.quote.slice(0,12000),text:input.text.slice(0,30000),locator:{revisionId:revision},
    annotations:input.annotations.filter(edition.belongs).map(({id,quote,pageNo,color}) =>
      ({id,quote,pageNo,color,locator:{revisionId:revision}}))
  }
  const view = edition.reading.data
  const block = view?.document.blocks.find(b => b.id === input.block) ?? view?.document.blocks[0]
  const translated = mode === 'zh' && view?.translation?.entries.find(e => e.blockId === block?.id && e.status === 'done')
  const text = (translated ? translated.text : block?.text ?? '').slice(0,12000)
  const selection = selected?.locator.documentId === doc?.revisionId && selected && selected.quote.length <= 20000 &&
    (!selected.locator.translationId || selected.locator.translationId === translation?.revisionId) ? selected : undefined
  const locator = selection?.locator ?? {
    documentId:doc?.revisionId, blockId:block?.id, charStart:0, charEnd:text.length,
    ...(translated ? { language:'zh-CN' as const,translationId:translation?.revisionId } : { language:'source' as const })
  }
  return {
    ...shared, capabilities:{...shared.capabilities,anchors:shared.capabilities.anchors &&
      !!(selection || (text && block?.kind !== 'table' && block?.kind !== 'formula'))},
    text:selection?.quote ?? text, quote:selection?.quote ?? '', locator:{revisionId:revision,...locator},
    annotations:edition.anchors.filter(a => !a.hidden && a.locator.documentId === doc?.revisionId &&
      (!a.locator.translationId || a.locator.translationId === translation?.revisionId))
      .map(({id,quote,locator:position}) => ({id,quote,locator:{...position,anchorId:id,revisionId:revision}}))
  }
}

function invalid(): never { throw Error('Invalid reader destination') }

export async function markFromReader(current: PluginReaderContext, params: unknown) {
  const target = params as PluginReaderTarget & {quote:string}
  const {projectId,paperId,locator:loc} = current
  if (!current.capabilities.anchors || current.mode === 'pdf' || !loc.documentId || !loc.blockId ||
      !loc.language || loc.charStart === undefined || loc.charEnd === undefined ||
      target?.projectId !== projectId || target.paperId !== paperId || !target.locator ||
      target.quote !== (current.quote || current.text)) invalid()
  const locator: ReadingLocation = {documentId:loc.documentId, blockId:loc.blockId, language:loc.language,
    charStart:loc.charStart,charEnd:loc.charEnd,translationId:loc.translationId,endBlockId:loc.endBlockId}
  for (const k of Object.keys(locator) as (keyof ReadingLocation)[]) {
    if (target.locator[k] !== locator[k]) invalid()
  }
  if (target.locator.revisionId && target.locator.revisionId !== loc.revisionId) invalid()
  const anchor = await ipc.invoke('literature.reading.mark',{projectId,paperId,locator,quote:target.quote})
  return {id:anchor.id}
}

export async function readerDestination(scope: PaperScope, input: unknown, structured: boolean): Promise<PaperLocation> {
  const target = input as PluginReaderTarget
  if (target?.projectId !== scope.projectId || target.paperId !== scope.paperId) invalid()
  const {page,annotationId,locator = {}} = target
  const {anchorId,documentId,blockId,translationId,revisionId} = locator
  if ([annotationId,anchorId,documentId,blockId,translationId,revisionId].some(
    id => id !== undefined && (typeof id !== 'string' || !id || id.length > 128))) invalid()
  if (anchorId || documentId || translationId || blockId) {
    if (!structured) invalid()
    if (anchorId) {
      const anchor = (await ipc.invoke('literature.reading.anchors',scope)).find(a=>a.id === anchorId)
      if (!anchor || (documentId && anchor.locator.documentId !== documentId)) invalid()
      return {page:null,anchor:anchorId}
    }
    if (!documentId || !blockId) invalid()
    const files = await ipc.invoke('literature.attachments.list',{...scope,history:true})
    if (!files.some(f => f.kind === 'document' && f.revisionId === documentId && !f.missing)) invalid()
    const view = await ipc.invoke('literature.reading.load',{...scope,documentId,translationId})
    if (!view.document.blocks.some(block => block.id === blockId) ||
        revisionId && view.document.sourceRevision !== revisionId) invalid()
    return {page:null,document:documentId,translation:translationId,block:blockId}
  }
  if (page !== undefined && (!Number.isSafeInteger(page) || page < 1)) invalid()
  const annotation = annotationId ? (await ipc.invoke('literature.annotations.list',scope)).find(a=>a.id === annotationId) : undefined
  if (annotationId && (!annotation || (revisionId && annotation.locator?.revisionId && revisionId !== annotation.locator.revisionId))) invalid()
  const revision = annotation?.locator?.revisionId ?? revisionId
  if (revision) {
    const files = await ipc.invoke('literature.attachments.list',{...scope,history:true})
    if (!files.some(f => f.kind === 'pdf' && f.revisionId === revision && !f.missing)) invalid()
  }
  if (annotation) return {page:annotation.pageNo,annotation:annotationId,revision}
  return {page:page ?? null,revision:revisionId}
}
