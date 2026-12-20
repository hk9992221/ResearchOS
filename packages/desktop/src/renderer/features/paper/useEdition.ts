import { useQuery } from '@tanstack/react-query'
import { useSearchParams } from 'react-router-dom'
import type { PaperAnnotation, ReadingMode } from '@researchos/shared'
import { ipc } from '../../lib/ipc'
import { useAttachments } from './Attachments'

export function useEdition(projectId: string, paperId: string) {
  const [params, setParams] = useSearchParams()
  const scope = { projectId, paperId }
  const fileQuery = useAttachments(projectId, paperId)
  const files = fileQuery.data ?? []
  const y = Number(params.get('vertical'))
  const vertical = params.has('vertical') && Number.isFinite(y) && y>=0 && y<=1 ? y : undefined
  const anchorId = params.get('anchor')
  const anchorsKey = ['literature', projectId, 'anchors', paperId]
  const anchors = useQuery({
    queryKey: anchorsKey,
    queryFn: () => ipc.invoke('literature.reading.anchors', scope),
    enabled: !!projectId && (!!anchorId || files.some(f => f.kind === 'document')),
    retry: false
  })
  const anchor = anchorId ? anchors.data?.find(a => a.id === anchorId) : undefined
  const linkedMark = params.get('annotation')
  const marks = useQuery({
    queryKey: ['literature', projectId, 'annotations', paperId],
    queryFn: () => ipc.invoke('literature.annotations.list', scope),
    enabled: !!projectId && !!linkedMark
  })
  const mark = linkedMark ? marks.data?.find(item => item.id === linkedMark) : undefined
  const find = (id?: string | null) => files.find(f => f.revisionId === id)
  const original = files.find(f => f.original)
  const explicit = params.get('revision') || mark?.locator?.revisionId
  const source = explicit ? find(explicit) : ((linkedMark || params.has('page')) && original) || files.find(f => f.primary)
  const translationId = anchor?.locator.translationId || params.get('translation')
  const documentId = anchor?.locator.documentId || params.get('document') || find(translationId)?.parentRevision
  const doc = documentId ? find(documentId) : files.find(f => f.kind === 'document' && !f.removed &&
    f.current && f.parentRevision === source?.revisionId)
  const pdf = doc ? find(doc.parentRevision) : source
  const translation = translationId ? find(translationId) : files.find(f => f.kind === 'translation' && f.current &&
    !f.removed && f.parentRevision === doc?.revisionId)
  const mode: ReadingMode = !documentId || (!anchor && params.get('mode') === 'pdf') ? 'pdf' : params.get('mode') === 'parallel' ? 'parallel' :
    (anchor?.locator.language === 'zh-CN' || (translationId && params.get('mode') !== 'original')) ? 'zh' : 'original'
  const requestedTranslation = mode === 'original' ? undefined : translation?.revisionId
  const reading = useQuery({
    queryKey: ['literature', projectId, 'reading', paperId, doc?.revisionId, requestedTranslation],
    queryFn: async () => {
      const req = {...scope,documentId:doc!.revisionId}
      if (requestedTranslation) {
        try {
          return await ipc.invoke('literature.reading.load',{...req,translationId:requestedTranslation})
        } catch {
          // Keep a healthy source readable even if the translation file was lost.
        }
      }
      return ipc.invoke('literature.reading.load',req)
    },
    enabled: !!doc && mode !== 'pdf', retry: false
  })
  const revision = pdf?.revisionId
  const pending = !!projectId && !!paperId && (fileQuery.isPending ||
    (!!anchorId && anchors.isPending) || (!!linkedMark && marks.isPending))
  const invalid = !pending && ((!!anchorId && !anchor) || (!!explicit && !find(explicit)) ||
    (!!doc && !!explicit && doc.parentRevision !== explicit) || (!!translation && translation.parentRevision !== doc?.revisionId) ||
    (!!documentId && !doc) || (!!translationId && !translation) || (!!pdf && pdf.kind !== 'pdf') ||
    (!!doc && doc.kind !== 'document') || (!!translation && translation.kind !== 'translation'))
  function belongs(item: PaperAnnotation) {
    const id = item.locator?.revisionId
    if (id) return id === revision
    if (item.locator?.fileHash && pdf) return item.locator.fileHash === pdf.hash
    return pdf ? pdf.original : true
  }

  function target(next: ReadingMode, location: { page?: number; block?: string; anchor?: string; annotation?: string;
    revision?: string; document?: string; translation?: string; vertical?:number } = {}) {
    const q = new URLSearchParams(params)
    for (const key of ['revision','document','translation','anchor','block','page','annotation','offset','q','mode','vertical']) q.delete(key)
    if (location.vertical !== undefined) q.set('vertical',String(location.vertical))
    if (location.anchor) {
      q.set('anchor', location.anchor)
      if (next === 'parallel') q.set('mode',next)
    } else if (next === 'pdf') {
      const to = location.revision ?? revision
      if (to) q.set('revision', to)
      if (mode !== 'pdf' && doc && to === doc.parentRevision) {
        q.set('mode','pdf')
        q.set('document',doc.revisionId)
        if (translation) q.set('translation',translation.revisionId)
      }
      if (location.page) q.set('page', String(location.page))
      if (location.annotation) q.set('annotation', location.annotation)
    } else {
      const to = location.document ?? doc?.revisionId
      if (to) q.set('document', to)
      const zh = location.translation ?? (!location.document || location.document === doc?.revisionId ? translation?.revisionId : undefined)
      if (zh) q.set('translation', zh)
      q.set('mode', next)
      if (location.block) q.set('block', location.block)
      if (location.page) q.set('page', String(location.page))
    }
    setParams(q, { replace: true })
  }
  return { pdf, revision, vertical, doc, translation, mode, reading, files, anchor, anchors: anchors.data ?? [],
    anchorsKey, invalid, pending, belongs, original, target, block: anchor?.locator.blockId || params.get('block') }
}

export type Edition = ReturnType<typeof useEdition>
