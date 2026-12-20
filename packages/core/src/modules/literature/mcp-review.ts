import { z } from 'zod'
import { appError, AppErrorCode } from '../../errors'
import { literatureValidators as validators } from '../../validation/literature'
import { ok, readTool, writeTool } from '../mcp/tools'
import type { HandlerContext, ToolDefinition } from '../mcp/types'
import { filterFields, paperFilters } from './mcp-library'
import { runtimeOf, serviceOf } from './mcp-runtime'

const project = validators['literature.matrix.get'].shape.projectId
const paper = validators['literature.matrix.save'].shape.paperId
const column = validators['literature.matrix.save'].shape.columnId
const hash = validators['literature.matrix.configure'].shape.base
const selection = { project_id: project, paper_ids: z.array(paper).max(10000).optional(), ...filterFields }
const target = { project_id: project, paper_id: paper }
const annotationTarget = { ...target, annotation_id: validators['literature.annotations.delete'].shape.annotationId }
const pageNo = z.number().int().min(1).max(100000)
const offset = z.number().int().nonnegative()
const annotationPatch = validators['literature.annotations.update'].shape

function selected(input: z.infer<z.ZodObject<typeof selection>>) {
  const filters = paperFilters(input)
  if (input.paper_ids && Object.values(filters).some(value => value !== undefined)) {
    throw appError(AppErrorCode.InvalidArgument, 'Choose paper_ids or filters')
  }
  return { projectId: input.project_id, ...(input.paper_ids ? { paperIds: input.paper_ids } : { filters }) }
}

function linked(ctx: HandlerContext, projectId: string, paperId: string) {
  const service = serviceOf(ctx)
  if (!service.isPaperLinked(projectId, paperId)) throw appError(AppErrorCode.NotFound, 'Paper is not linked to this project')
  return service
}

function annotation(ctx: HandlerContext, input: z.infer<z.ZodObject<typeof annotationTarget>>, expected: string) {
  const service = linked(ctx, input.project_id, input.paper_id)
  const mark = service.listAnnotations(input.project_id, input.paper_id).find(item => item.id === input.annotation_id)
  if (!mark) throw appError(AppErrorCode.NotFound, 'Annotation not found in selected paper')
  if (mark.updatedAt !== expected) throw appError(AppErrorCode.Conflict, 'Annotation changed')
  return { service, mark }
}

export function createReviewTools(): ToolDefinition[] {
  return [
    readTool({ name: 'literature_matrix_get', title: 'Literature matrix', description: 'Read matrix columns, layout base, paper rows and cell revisions. Select papers or filters.',
      inputSchema: selection,
      handler: (ctx, input) => ok({ ...serviceOf(ctx).matrix.get(selected(input)) }) }),
    readTool({
      name: 'literature_matrix_suggest', title: 'Suggest comparison columns',
      description: 'Preview new columns without saving or extracting cells. With user approval, send 1–50 selected titles, abstracts (or opening PDF excerpts) and existing field names to the configured AI model. Returns base, existing columns and editable suggestions. Preserve existing IDs when appending approved suggestions via literature_matrix_configure.',
      annotations: { openWorldHint: true },
      inputSchema: {
        project_id: project,
        paper_ids: validators['literature.matrix.suggest'].shape.paperIds,
        language: validators['literature.matrix.suggest'].shape.language.describe('Output language, default zh')
      },
      handler: async (ctx, input) => ok(await serviceOf(ctx).matrix.suggest({
        projectId: input.project_id, paperIds: input.paper_ids, language: input.language
      }))
    }),
    writeTool({ name: 'literature_matrix_configure', title: 'Configure matrix', description: 'Replace ordered columns using the current layout base. Omitted existing columns and their cells are removed.',
      inputSchema: { project_id: project, base: hash, columns: validators['literature.matrix.configure'].shape.columns },
      handler: (ctx, input) => ok({ ...serviceOf(ctx).matrix.configure({ projectId: input.project_id, base: input.base, columns: input.columns }) }) }),
    writeTool({ name: 'literature_matrix_save', title: 'Save matrix cell', description: 'Save, confirm or clear a cell (entry=null). Supply null base for empty cells, otherwise the current cell revision.',
      inputSchema: { ...target, column_id: column, base: validators['literature.matrix.save'].shape.base, entry: validators['literature.matrix.save'].shape.entry },
      handler: (ctx, input) => ok({ cell: serviceOf(ctx).matrix.save({ projectId: input.project_id, paperId: input.paper_id,
        columnId: input.column_id, base: input.base, entry: input.entry }, 'mcp') }) }),
    writeTool({ name: 'literature_matrix_extract', title: 'Extract matrix values', description: 'Use the configured AI provider to extract draft cells. This sends selected paper text and, when include_notes=true, personal notes to the provider. Confirm drafts separately.',
      inputSchema: { ...target, base: hash, column_ids: validators['literature.matrix.extract'].shape.columnIds, include_notes: z.boolean() },
      handler: async (ctx, input) => ok({ ...await serviceOf(ctx).matrix.extract({ projectId: input.project_id, paperId: input.paper_id,
        base: input.base, columnIds: input.column_ids, includeNotes: input.include_notes }) }) }),
    readTool({ name: 'literature_matrix_freeze', title: 'Freeze confirmed matrix material', description: 'Read a confirmed non-missing cell and its exact revision, ready for a writing request.',
      inputSchema: { ...target, column_id: column },
      handler: (ctx, input) => {
        const service = linked(ctx, input.project_id, input.paper_id)
        const matrix = service.matrix.get({ projectId: input.project_id, paperIds: [input.paper_id] })
        const cell = matrix.rows[0]?.cells.find(item => item.columnId === input.column_id)
        const field = matrix.columns.find(item => item.id === input.column_id)
        if (!cell || !field || !cell.confirmed || cell.missing || !cell.value) throw appError(AppErrorCode.Conflict, 'Matrix cell is missing or not confirmed')
        return ok({ source: { kind: 'matrix', id: input.paper_id + '_' + input.column_id, paperId: input.paper_id, columnId: input.column_id, excerpt: cell.value, version: cell.revision }, cell, column: field })
      } }),
    readTool({ name: 'literature_overview_comparison', title: 'Compare papers', description: 'Read paper-note fields and matrix values with selection, missing IDs and paging.',
      inputSchema: { ...selection, offset: offset.optional(), limit: z.number().int().min(1).max(200).optional() },
      handler: (ctx, input) => ok({ ...serviceOf(ctx).matrix.comparison({ ...selected(input), offset: input.offset ?? 0, limit: input.limit ?? 50 }) }) }),
    readTool({ name: 'literature_subscription_list', title: 'List subscriptions', description: 'Read tracked feeds, latest entries and errors.', inputSchema: { project_id: project },
      handler: (ctx, input) => ok({ subscriptions: serviceOf(ctx).library.subscriptions(input.project_id) }) }),
    readTool({ name: 'literature_subscription_results', title: 'Subscription results', description: 'Read deduplicated feed results and their disposition, batch, read, imported and new status.',
      inputSchema: { project_id: project }, handler: (ctx, input) => ok({ results: serviceOf(ctx).library.subscriptionResults(input.project_id) }) }),
    writeTool({ name: 'literature_subscription_state', title: 'Set subscription result state', description: 'Set read state and/or disposition of a project result.',
      inputSchema: { project_id: project, result_id: validators['literature.library.subscriptionState'].shape.resultId,
        read: z.boolean().optional(), disposition: validators['literature.library.subscriptionState'].shape.disposition },
      handler: (ctx, input) => {
        if (input.read === undefined && input.disposition === undefined) throw appError(AppErrorCode.InvalidArgument, 'Supply read or disposition')
        return ok(serviceOf(ctx).library.subscriptionState(input.project_id, input.result_id, { read: input.read, disposition: input.disposition }))
      } }),
    writeTool({ name: 'literature_subscription_seen', title: 'Mark subscription batch seen', description: 'Advance seen batch for this project.',
      inputSchema: { project_id: project, batch: validators['literature.library.subscriptionSeen'].shape.batch },
      handler: (ctx, input) => ok(serviceOf(ctx).library.subscriptionSeen(input.project_id, input.batch)) }),
    writeTool({ name: 'literature_subscription_create', title: 'Create subscription', description: 'Create a keyword, author or journal feed and fetch current results from the literature provider.',
      inputSchema: { project_id: project, kind: validators['literature.library.subscribe'].shape.kind, value: validators['literature.library.subscribe'].shape.value },
      handler: async (ctx, input) => ok(await serviceOf(ctx).library.subscribe(input.project_id, input.kind, input.value)) }),
    writeTool({ name: 'literature_subscription_delete', title: 'Remove subscription', description: 'Stop tracking the selected feed; previously collected results are retained.',
      inputSchema: { project_id: project, subscription_id: validators['literature.library.unsubscribe'].shape.id },
      handler: (ctx, input) => ok(serviceOf(ctx).library.unsubscribe(input.project_id, input.subscription_id)) }),
    writeTool({ name: 'literature_subscription_refresh', title: 'Refresh subscription', description: 'Fetch fresh entries from the literature provider for a tracked feed.',
      inputSchema: { project_id: project, subscription_id: validators['literature.library.refreshFeed'].shape.id },
      handler: async (ctx, input) => ok({ subscription: await serviceOf(ctx).library.refreshFeed(input.project_id, input.subscription_id) }) }),
    readTool({ name: 'paper_pdf_find', title: 'Find PDF text', description: 'Search managed PDF pages in reader order. Returns exact Unicode code-point ranges, quote, copy hash, unreadable/empty pages and next_page.',
      inputSchema: { ...target, q: z.string().trim().min(1).max(1000), start_page: pageNo.optional(), max_pages: z.number().int().min(1).max(100).optional(), expected_file_hash: hash.optional() },
      handler: async (ctx, input) => ok(await serviceOf(ctx).pdf.find(input.project_id, input.paper_id, input.q, input.start_page ?? 1, input.max_pages ?? 25, ctx.signal, input.expected_file_hash)) }),
    readTool({ name: 'paper_annotation_list', title: 'List PDF annotations', description: 'Read project paper annotations with locators and revisions.',
      inputSchema: target, handler: (ctx, input) => ok({ annotations: linked(ctx, input.project_id, input.paper_id).listAnnotations(input.project_id, input.paper_id) }) }),
    writeTool({ name: 'paper_annotation_create', title: 'Create PDF highlight', description: 'Create a highlight from a verified exact PDF text range and the current PDF file hash. Range is half-open Unicode code points.',
      inputSchema: { ...target, page_no: pageNo, char_start: offset, char_end: offset, expected_file_hash: hash, quote: z.string().min(1).max(20000),
        color: annotationPatch.color, note_id: annotationPatch.noteId, evidence_id: annotationPatch.evidenceId },
      handler: async (ctx, input) => {
        const service = linked(ctx, input.project_id, input.paper_id)
        await service.pdf.verify(input.project_id, input.paper_id, input.expected_file_hash, input.page_no, input.char_start, input.char_end, input.quote, ctx.signal)
        const mark = service.createAnnotation(input.project_id, input.paper_id, { pageNo: input.page_no, rects: [], quote: input.quote, color: input.color, noteId: input.note_id,
          evidenceId: input.evidence_id, locator: { pageNo: input.page_no, charStart: input.char_start, charEnd: input.char_end, fileHash: input.expected_file_hash } }, 'mcp')
        runtimeOf(ctx).changed?.(input.project_id)
        return ok({ annotation: mark })
      } }),
    writeTool({ name: 'paper_annotation_update', title: 'Update PDF annotation', description: 'Update color and associated note/evidence. Quote changes are permitted for older annotations without exact ranges.',
      inputSchema: { ...annotationTarget, expected_updated_at: z.string().min(1), quote: annotationPatch.quote, color: annotationPatch.color, note_id: annotationPatch.noteId, evidence_id: annotationPatch.evidenceId },
      handler: (ctx, input) => {
        const { service } = annotation(ctx, input, input.expected_updated_at)
        const result = service.updateAnnotation(input.project_id, input.annotation_id, { quote: input.quote, color: input.color, noteId: input.note_id, evidenceId: input.evidence_id })
        runtimeOf(ctx).changed?.(input.project_id)
        return ok({ annotation: result })
      } }),
    writeTool({ name: 'paper_annotation_delete', title: 'Delete PDF annotation', description: 'Delete only the selected paper annotation using the last read updated_at.',
      inputSchema: { ...annotationTarget, expected_updated_at: z.string().min(1) },
      handler: (ctx, input) => {
        const { service } = annotation(ctx, input, input.expected_updated_at)
        const result = service.deleteAnnotation(input.project_id, input.annotation_id)
        runtimeOf(ctx).changed?.(input.project_id)
        return ok(result)
      } })
  ]
}
