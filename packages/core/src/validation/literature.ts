import { z } from 'zod'

import type { LiteratureCommands } from '@researchos/shared'

import { isValidId } from '../ids'

/**
 * Zod boundary for every `literature.*` IPC command. The service re-validates
 * semantics (archived state, Zotero source, unicity); these schemas pin the
 * wire shape so unknown keys are INVALID_ARGUMENT, never INTERNAL.
 */

const id = z.string().refine((value) => isValidId(value), 'expected a lowercase UUIDv7')
const projectId = id
const minerMode = z.enum(['lite', 'precision'])
const readingFile = z.strictObject({ paperId: id, revisionId: id })
const libraryId = z.string().min(1).max(64)
const isoDate = z.string().min(1)

const rect = z
  .strictObject({
    x: z.number().finite(),
    y: z.number().finite(),
    width: z.number().finite().nonnegative(),
    height: z.number().finite().nonnegative()
  })
  .strict()

const locator = z
  .strictObject({
    pageNo: z.number().int().min(1).optional(),
    revisionId: z.string().refine(isValidId).optional(),
    anchorId: z.string().refine(isValidId).optional(),
    fileHash: z.string().max(64).optional(),
    blockNo: z.number().int().min(0).optional(),
    charStart: z.number().int().min(0).optional(),
    charEnd: z.number().int().min(0).optional(),
    heading: z.string().optional(),
    fieldId: z.string().optional(),
    rects: z.array(rect).optional()
  })
  .strict()

const fields = z
  .strictObject({
    summary: z.string().max(100_000),
    problem: z.string().max(100_000),
    method: z.string().max(100_000),
    contribution: z.string().max(100_000),
    limitations: z.string().max(100_000),
    understanding: z.string().max(100_000)
  })
  .strict()

const importSelection = z.discriminatedUnion('kind', [
  z
    .strictObject({
      kind: z.literal('items'),
      folderId: id.optional(),
      libraryId,
      itemKeys: z.array(z.string().min(1)).min(1)
    })
    .strict(),
  z
    .strictObject({
      kind: z.literal('collection'),
      folderId: id.optional(),
      libraryId,
      collectionKey: z.string().min(1),
      includeSubcollections: z.boolean().optional()
    })
    .strict()
])

const comment = z.string().max(4000).refine(value => !value.includes('\0')).optional()
const markColor = z.string().regex(/^#[a-fA-F0-9]{8}$/u).optional()
const annotationInput = z
  .strictObject({
    pageNo: z.number().int().min(1),
    rects: z.array(rect),
    quote: z.string().max(20_000),
    comment,
    color: z.string().max(64).nullable().optional(),
    noteId: id.nullable().optional(),
    evidenceId: id.nullable().optional(),
    locator: locator.nullable().optional()
  })
  .strict()

export const readingStatus = z.enum(['unread', 'reading', 'read', 'studied'])
const label = (max: number) => z.string().trim().min(1).max(max).regex(/^[^\u0000-\u001f]+$/u)
const tag = z.strictObject({ name: label(50), color: z.string().regex(/^#[\da-fA-F]{6}$/u) })
export const organizePatch = z.strictObject({
  readingStatus: readingStatus.optional(),
  addTags: z.array(tag).max(50).optional(),
  removeTags: z.array(label(50)).max(50).optional()
}).refine((p) => !!(p.readingStatus || p.addTags?.length || p.removeTags?.length))

export const citation = z.strictObject({
  title: z.string().trim().min(1).max(10000),
  authors: z.array(z.string().max(1000)).max(2000),
  year: z.number().int().min(1000).max(9999).optional(),
  doi: z.string().max(2048).optional(),
  venue: z.string().max(4096).optional(),
  url: z.string().max(8192).optional(),
  citationKey: z.string().max(512).optional(),
  itemType: z.string().max(128).optional(),
  volume: z.string().max(128).optional(),
  issue: z.string().max(128).optional(),
  pages: z.string().max(256).optional(),
  publishedDate: z.string().regex(/^\d{4}(?:-\d{2}(?:-\d{2})?)?$/u).optional(),
  abstract: z.string().max(200000).optional(),
  references: z.array(z.string().max(2048)).max(2000).optional()
})

const paperFilters = {
  tag: label(50).optional(),
  author: label(512).optional(),
  year: z.number().int().min(1000).max(9999).optional(),
  readingStatus: readingStatus.optional(),
  folderId: id.nullable().optional(),
  q: z.string().optional(),
  fileState: z.enum(['ok', 'missing']).optional(),
  sourceState: z.enum(['ok', 'missing', 'unreadable']).optional(),
  hasNote: z.boolean().optional()
}

const matrixBase = z.string().regex(/^[0-9a-f]{64}$/)
const matrixColumn = z.strictObject({
  id: id.optional(), name: label(80), instruction: z.string().trim().max(500)
})
const matrixEntry = z.strictObject({
  value: z.string().trim().max(2000),
  missing: z.boolean(),
  confirmed: z.boolean(),
  source: z.enum(['pdf', 'annotation', 'abstract', 'note', 'manual']),
  page: z.number().int().min(1).max(100000).nullable(),
  quote: z.string().trim().max(4000),
  locator: z.string().trim().max(200),
  annotationId: id.optional(), anchorId:id.optional(), revisionId:id.optional()
})

const validators = {
  'literature.overview.comparison': z.union([
    z.strictObject({ projectId, offset: z.number().int().nonnegative(), limit: z.number().int().min(1).max(200), paperIds: z.array(id).max(10000) }),
    z.strictObject({ projectId, offset: z.number().int().nonnegative(), limit: z.number().int().min(1).max(200), filters: z.strictObject(paperFilters) }),
    z.strictObject({ projectId, offset: z.number().int().nonnegative(), limit: z.number().int().min(1).max(200) })
  ]),
  'literature.attachments.list': z.strictObject({ projectId, paperId: id, history: z.boolean().optional() }),
  'literature.attachments.add': z.strictObject({ projectId, paperId: id, replace: id.optional() }),
  'literature.attachments.update': z.strictObject({ projectId, paperId: id, id,
    action: z.enum(['primary','remove','rename']), name: z.string().trim().min(1).max(240).optional() }),
  'literature.attachments.export': z.strictObject({ projectId, paperId: id, revisionId: id }),
  'literature.reading.load': z.strictObject({ projectId, paperId:id, documentId:id, translationId:id.optional() }),
  'literature.reading.anchors': z.strictObject({ projectId, paperId:id }),
  'literature.reading.decorate': z.strictObject({ projectId, paperId:id, id, comment, color:markColor, hidden:z.boolean().optional() }),
  'literature.reading.jobs': z.strictObject({ projectId }),
  'literature.reading.mark': z.strictObject({ projectId, paperId:id, comment, color:markColor, quote:z.string().min(1).max(20000),
    locator: z.strictObject({ documentId:id, translationId:id.optional(), blockId:z.string().min(1).max(128),
      endBlockId:z.string().min(1).max(128).optional(), language:z.enum(['source','zh-CN']),
      charStart:z.number().int().nonnegative(), charEnd:z.number().int().nonnegative() }) }),
  'literature.reading.configure': z.strictObject({token:z.string().trim().min(1).max(8192).nullable().optional()}),
  'literature.reading.check': z.strictObject({
    projectId, items: z.array(readingFile.partial({ revisionId: true })).min(1).max(200)
  }),
  'literature.reading.progress': z.strictObject({
    projectId, items: z.array(readingFile).min(1).max(200)
  }),
  'literature.reading.batch': z.strictObject({
    projectId, items: z.array(readingFile.extend({documentId:id.optional()})).min(1).max(200),
    mode: minerMode, translate:z.boolean(), confirmed:z.literal(true), reparse:z.boolean().optional(),
    glossary:z.string().max(8000).optional(), model:z.string().max(512).optional()
  }),
  'literature.reading.start': z.strictObject({projectId,paperId:id,revisionId:id,documentId:id.optional(),mode:minerMode.optional(),
    translate:z.boolean(),confirmed:z.literal(true),reparse:z.boolean().optional(),refreshTranslation:z.boolean().optional(),glossary:z.string().max(8000).optional(),
    model:z.string().max(512).optional()}),
  'literature.reading.status': z.strictObject({projectId,paperId:id,revisionId:id}),
  'literature.reading.cancel': z.strictObject({projectId,paperId:id,revisionId:id}),
  'literature.matrix.get': z.strictObject({
    projectId, paperIds: z.array(id).max(10000).optional(), filters: z.strictObject(paperFilters).optional()
  }),
  'literature.matrix.suggest': z.strictObject({
    projectId, paperIds: z.array(id).min(1).max(50), language: z.enum(['zh', 'en']).optional()
  }),
  'literature.matrix.configure': z.strictObject({
    projectId, base: matrixBase, columns: z.array(matrixColumn).max(40)
  }),
  'literature.matrix.save': z.strictObject({
    projectId, paperId: id, columnId: id, base: id.nullable(), entry: matrixEntry.nullable()
  }),
  'literature.matrix.extract': z.strictObject({
    projectId, paperId: id, columnIds: z.array(id).min(1).max(40), base: matrixBase, includeNotes: z.boolean()
  }),
  'literature.library.organization': z.strictObject({ projectId }),
  'literature.library.organize': z.strictObject({
    projectId, paperIds: z.array(id).min(1).max(10000), patch: organizePatch
  }),
  'literature.library.saveSmart': z.strictObject({ projectId, name: label(80), filters: z.strictObject(paperFilters) }),
  'literature.library.deleteSmart': z.strictObject({ projectId, id }),
  'literature.library.merge': z.strictObject({ projectId, primaryId: id, otherIds: z.array(id).min(1).max(1000) }),
  'literature.library.unmerge': z.strictObject({ projectId, paperId: id }),
  'literature.library.duplicates': z.strictObject({ projectId }),
  'literature.library.parseBib': z.strictObject({
    text: z.string().min(1).max(8 * 1024 * 1024), format: z.enum(['bibtex', 'ris', 'endnote'])
  }),
  'literature.library.importEntries': z.strictObject({
    projectId, entries: z.array(citation).min(1).max(2000), folderId: id.optional()
  }),
  'literature.library.metadata': z.strictObject({ projectId, paperId: id }),
  'literature.library.updateEntry': z.strictObject({ projectId, paperId: id, entry: citation }),
  'literature.library.discover': z.strictObject({
    kind: z.enum(['cites', 'references', 'keyword', 'author', 'journal', 'doi', 'title']), value: label(2048)
  }),
  'literature.library.subscriptions': z.strictObject({ projectId }),
  'literature.library.subscriptionResults': z.strictObject({ projectId }),
  'literature.library.subscriptionState': z.strictObject({ projectId, resultId: z.string().min(1).max(2048),
    read: z.boolean().optional(), disposition: z.enum(['pending', 'later', 'ignored']).optional() }),
  'literature.library.subscriptionSeen': z.strictObject({ projectId, batch: z.number().int().nonnegative() }),
  'literature.library.subscribe': z.strictObject({
    projectId, kind: z.enum(['keyword', 'author', 'journal']), value: label(300)
  }),
  'literature.library.unsubscribe': z.strictObject({ projectId, id }),
  'literature.library.refreshFeed': z.strictObject({ projectId, id }),
  'literature.library.watches': z.strictObject({ projectId }),
  'literature.library.watch': z.strictObject({ projectId }),
  'literature.library.unwatch': z.strictObject({ projectId, id }),

  'literature.zotero.status': z.strictObject({ refresh: z.boolean().optional() }),
  'literature.zotero.libraries': z.undefined(),
  'literature.zotero.collections': z.strictObject({ libraryId }),
  'literature.zotero.items': z.strictObject({
    libraryId,
    collectionKey: z.string().optional(),
    query: z.string().optional(),
    limit: z.number().int().min(1).max(100).optional(),
    offset: z.number().int().min(0).optional()
  }),

  'literature.folders.list': z.strictObject({ projectId }),
  'literature.folders.create': z.strictObject({ projectId, name: z.string(), parentId: id.nullable() }),
  'literature.folders.update': z.strictObject({
    projectId, id, name: z.string().optional(), parentId: id.nullable().optional()
  }).refine((value) => value.name !== undefined || value.parentId !== undefined),
  'literature.folders.delete': z.strictObject({ projectId, id }),
  'literature.folders.file': z.strictObject({
    projectId, folderId: id, paperIds: z.array(id).min(1), action: z.enum(['add', 'move', 'remove'])
  }),
  'literature.folders.import': z.strictObject({ projectId, folderId: id.optional() }),
  'literature.import.preview': z.strictObject({ projectId, selection: importSelection }),
  'literature.import.start': z.strictObject({ projectId, selection: importSelection }),
  'literature.import.report': z.strictObject({ jobId: z.string().min(1) }),

  'literature.papers.bibtex': z.union([
    z.strictObject({ projectId, paperIds: z.array(id).min(1) }),
    z.strictObject({ projectId, filters: z.strictObject(paperFilters) })
  ]),
  'literature.papers.list': z.strictObject({
    projectId,
    ...paperFilters,
    limit: z.number().int().min(1).max(200).optional(),
    offset: z.number().int().min(0).optional()
  }),
  'literature.papers.get': z.strictObject({ projectId, paperId: id }),
  'literature.papers.link': z.strictObject({ projectId, paperId: id }),
  'literature.papers.pin': z.strictObject({ projectId, paperId: id, pinned: z.boolean() }),
  'literature.papers.unlink': z.strictObject({ projectId, paperId: id }),

  'literature.paperNote.get': z.strictObject({ projectId, paperId: id }),
  'literature.paperNote.create': z.strictObject({ projectId, paperId: id }),
  'literature.paperNote.saveFields': z.strictObject({
    projectId,
    paperId: id,
    fields,
    title: z.string().min(1).max(200).optional(),
    expectedUpdatedAt: isoDate.optional()
  }),
  'literature.paperNote.saveBody': z.strictObject({
    projectId,
    paperId: id,
    markdown: z.string().max(5 * 1024 * 1024),
    baseHash: z.string()
  }),

  'literature.overview.get': z.strictObject({ projectId }),
  'literature.overview.save': z.strictObject({
    projectId,
    markdown: z.string().max(5 * 1024 * 1024),
    baseHash: z.string().optional()
  }),

  'literature.sync.check': z.strictObject({
    projectId: projectId.optional(),
    paperIds: z.array(id).optional()
  }),
  'literature.sync.apply': z.strictObject({
    projectId,
    decisions: z.array(
      z
        .strictObject({ paperId: id, action: z.enum(['overwrite', 'skip']) })
        .strict()
    )
  }),
  'literature.sync.refreshMetadata': z.strictObject({
    projectId: projectId.optional(),
    paperIds: z.array(id).optional()
  }),

  'literature.annotations.create': z.strictObject({
    projectId,
    paperId: id,
    annotation: annotationInput
  }),
  'literature.annotations.list': z.strictObject({ projectId, paperId: id }),
  'literature.annotations.update': z.strictObject({
    projectId,
    annotationId: id,
    quote: z.string().max(20_000).optional(),
    comment,
    color: z.string().max(64).nullable().optional(),
    noteId: id.nullable().optional(),
    evidenceId: id.nullable().optional()
  }),
  'literature.annotations.delete': z.strictObject({ projectId, annotationId: id })
} satisfies { [C in keyof LiteratureCommands]: z.ZodType<LiteratureCommands[C]['req']> }

export type LiteratureValidators = typeof validators
export type LiteratureChannel = keyof LiteratureValidators

export const literatureValidators = validators

export function literatureValidator<C extends LiteratureChannel>(
  channel: C
): { parse(input: unknown): LiteratureCommands[C]['req'] } {
  return validators[channel]
}
