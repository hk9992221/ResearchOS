import { z } from 'zod'
import { isAppError, type ImportReport, type PaperFilters, type PaperFolder } from '@researchos/shared'
import { appError, AppErrorCode } from '../../errors'
import { organizePatch, readingStatus } from '../../validation/literature'
import type { ConfirmationEffect } from '../mcp/executors'
import { argsHash } from '../mcp/idempotency'
import { cancelled } from '../mcp/jobs'
import { confirmTool, jobQueued, jobTool, ok, pending, readTool, writeTool } from '../mcp/tools'
import type { HandlerContext, ToolDefinition } from '../mcp/types'
import { confirmationsOf, runtimeOf, serviceOf, submitJob, type LiteratureMcpRuntime } from './mcp-runtime'

const projectId = z.string().min(1).describe('项目 ID')
const folderId = z.string().min(1).describe('项目文献文件夹 ID')
const parentId = folderId.nullable().optional().describe('父文件夹 ID，null 表示根目录')
const folderName = z.string().trim().min(1).max(255).describe('单层文件夹名称')
const paperIds = z.array(z.string().min(1)).min(1).describe('当前项目已关联的文献 ID，按传入顺序去重')

export const filterFields = {
  tag: z.string().trim().min(1).max(50).optional(),
  author: z.string().trim().min(1).max(512).optional(),
  year: z.number().int().min(1000).max(9999).optional(),
  reading_status: readingStatus.optional(),
  folder_id: folderId.nullable().optional().describe('含子文件夹，null 表示未归类，省略则不限制'),
  q: z.string().optional().describe('文献关键词'),
  file_state: z.enum(['ok', 'missing']).optional().describe('本地副本状态'),
  source_state: z.enum(['ok', 'missing', 'unreadable']).optional().describe('上游文件状态'),
  has_note: z.boolean().optional().describe('是否有论文笔记')
}
const bibFields = { project_id: projectId, paper_ids: paperIds.optional(), ...filterFields }
type Filters = z.infer<z.ZodObject<typeof filterFields>>

export function paperFilters(input: Filters): PaperFilters {
  return {
    tag: input.tag, author: input.author, year: input.year, readingStatus: input.reading_status,
    folderId: input.folder_id, q: input.q, fileState: input.file_state,
    sourceState: input.source_state, hasNote: input.has_note
  }
}

function bibtex(ctx: HandlerContext, input: z.infer<z.ZodObject<typeof bibFields>>) {
  const projectId = input.project_id
  const filters = paperFilters(input)
  if (input.paper_ids !== undefined) {
    if (!input.paper_ids.length || Object.values(filters).some((value) => value !== undefined)) {
      throw appError(AppErrorCode.InvalidArgument, 'paper_ids 不能为空，也不能与筛选条件同时使用')
    }
    return serviceOf(ctx).bibtex({ projectId, paperIds: input.paper_ids })
  }
  return serviceOf(ctx).bibtex({ projectId, filters })
}

function folderView(folder: PaperFolder) {
  return { folder_id: folder.id, parent_id: folder.parentId, name: folder.name, count: folder.count }
}

const deletion = z.strictObject({ project_id: projectId, folder_id: folderId, expected_hash: z.string().min(1) })

export function createFolderDeleteEffect(runtime: () => LiteratureMcpRuntime): ConfirmationEffect {
  return ({ args }) => {
    const input = deletion.parse(args)
    const api = runtime()
    const result = api.service().folders.delete(input.project_id, input.folder_id, input.expected_hash)
    api.changed?.(input.project_id, input.folder_id)
    return result
  }
}

function reportView(report: ImportReport) {
  return {
    ...(report.rootFolderId ? { root_folder_id: report.rootFolderId } : {}),
    ...(report.folderCount !== undefined ? { folder_count: report.folderCount } : {}),
    imported: report.outcomes
      .filter((outcome) => outcome.status === 'imported')
      .map((outcome) => ({ key: outcome.key, paper_id: outcome.paperId })),
    reused: report.outcomes
      .filter((outcome) => outcome.status === 'reused')
      .map((outcome) => ({ key: outcome.key, paper_id: outcome.paperId })),
    skipped: report.outcomes
      .filter((outcome) => outcome.status === 'skipped' || outcome.status === 'needs_attachment')
      .map((outcome) => ({ key: outcome.key, status: outcome.status })),
    unsatisfied: report.outcomes
      .filter((outcome) => outcome.status === 'needs_attachment')
      .map((outcome) => ({ key: outcome.key })),
    failed: report.outcomes
      .filter((outcome) => outcome.status === 'failed')
      .map((outcome) => ({ key: outcome.key, error: outcome.error })),
    counts: {
      imported: report.imported,
      linked: report.reused,
      skipped: report.skipped,
      failed: report.failed
    }
  }
}

export function createLibraryTools(): ToolDefinition[] {
  return [
    readTool({
      name: 'paper_organization',
      title: '文献整理信息',
      description: '获取项目标签和智能文件夹。view=duplicates 时仅返回疑似重复的文献分组。',
      inputSchema: { project_id: projectId, view: z.enum(['folders', 'duplicates']).optional() },
      handler: (ctx, input) => {
        const library = serviceOf(ctx).library
        if (input.view === 'duplicates') {
          const groups = library.duplicates(input.project_id)
          return ok({ groups: groups.map(g => ({
            reason: g.reason,
            papers: g.papers.map(p => ({ paper_id: p.id, title: p.metadata.title }))
          })) })
        }
        const org = library.organization(input.project_id)
        return ok({ tags: org.tags, smart_folders: org.smartFolders.map(f => ({
          id: f.id, name: f.name, filters: {
            q: f.filters.q, folder_id: f.filters.folderId, tag: f.filters.tag,
            author: f.filters.author, year: f.filters.year, reading_status: f.filters.readingStatus,
            file_state: f.filters.fileState, source_state: f.filters.sourceState, has_note: f.filters.hasNote
          }
        })) })
      }
    }),
    writeTool({
      name: 'paper_organize',
      title: '批量整理文献',
      description: '修改选中文献的阅读状态或增删标签，颜色为 #RRGGBB。',
      inputSchema: {
        project_id: projectId, paper_ids: paperIds.max(10000), reading_status: filterFields.reading_status,
        add_tags: organizePatch.shape.addTags, remove_tags: organizePatch.shape.removeTags
      },
      handler: (ctx, input) => {
        const patch = organizePatch.safeParse({
          readingStatus: input.reading_status, addTags: input.add_tags, removeTags: input.remove_tags
        })
        if (!patch.success) throw appError(AppErrorCode.InvalidArgument, '请选择阅读状态或标签')
        const result = serviceOf(ctx).library.organize(input.project_id, input.paper_ids, patch.data)
        runtimeOf(ctx).changed?.(input.project_id)
        return ok(result)
      }
    }),
    writeTool({
      name: 'paper_smart_create',
      title: '保存智能文件夹',
      description: '保存当前文献筛选条件，匹配内容随项目更新。',
      inputSchema: { project_id: projectId, name: z.string().trim().min(1).max(80), ...filterFields },
      handler: (ctx, input) => {
        const result = serviceOf(ctx).library.saveSmart(input.project_id, input.name, paperFilters(input))
        runtimeOf(ctx).changed?.(input.project_id)
        return ok(result)
      }
    }),
    writeTool({
      name: 'paper_versions',
      title: '合并或拆分文献版本',
      description: 'merge 将 paper_ids 归入 primary_id，保留每份原文件与批注。unmerge 还原整组。',
      inputSchema: {
        project_id: projectId, action: z.enum(['merge', 'unmerge']),
        primary_id: z.string().min(1), paper_ids: paperIds.max(1000).optional()
      },
      handler: (ctx, input) => {
        const library = serviceOf(ctx).library
        if ((input.action === 'merge') !== Boolean(input.paper_ids)) {
          throw appError(AppErrorCode.InvalidArgument, '仅合并时需要 paper_ids')
        }
        const result = input.action === 'merge'
          ? library.merge(input.project_id, input.primary_id, input.paper_ids ?? [])
          : library.unmerge(input.project_id, input.primary_id)
        runtimeOf(ctx).changed?.(input.project_id)
        return ok(result)
      }
    }),
    writeTool({
      name: 'paper_import_bibliography',
      title: '导入书目文本',
      description: '导入 BibTeX、RIS 或 EndNote XML 文本，最多 2000 条。按 DOI 或书目信息复用。',
      inputSchema: {
        project_id: projectId, format: z.enum(['bibtex', 'ris', 'endnote']),
        text: z.string().min(1).max(8 * 1024 * 1024), folder_id: folderId.optional()
      },
      handler: (ctx, input) => {
        const library = serviceOf(ctx).library
        const entries = library.parseBib(input.text, input.format)
        if (!entries.length || entries.length > 2000) throw appError(AppErrorCode.InvalidArgument, '请导入 1–2000 条有效文献')
        const result = library.importEntries(input.project_id, entries, input.folder_id, 'mcp')
        runtimeOf(ctx).changed?.(input.project_id)
        return ok(result)
      }
    }),
    readTool({
      name: 'paper_folder_list',
      title: '文献文件夹列表',
      description: '返回项目的完整文献文件夹树。parent_id 为 null 表示顶层，count 为含子文件夹的去重文献数。',
      inputSchema: { project_id: projectId },
      handler: (ctx, input) => ok({ folders: serviceOf(ctx).folders.list(input.project_id).map(folderView) })
    }),
    writeTool({
      name: 'paper_folder_create',
      title: '创建文献文件夹',
      description: '在项目根目录或指定父文件夹下创建文件夹。可用返回的 folder_id 继续创建下一级。',
      inputSchema: { project_id: projectId, parent_id: parentId, name: folderName },
      handler: (ctx, input) => {
        const folder = serviceOf(ctx).folders.create(input.project_id, input.parent_id ?? null, input.name)
        runtimeOf(ctx).changed?.(input.project_id, folder.id)
        return ok({ folder: folderView(folder) })
      }
    }),
    writeTool({
      name: 'paper_folder_update',
      title: '编辑文献文件夹',
      description: '重命名或连同子树一起移动，未指定的属性保持原值。不能移入自身或子文件夹。',
      inputSchema: { project_id: projectId, folder_id: folderId, parent_id: parentId, name: folderName.optional() },
      handler: (ctx, input) => {
        if (input.parent_id === undefined && input.name === undefined) {
          throw appError(AppErrorCode.InvalidArgument, '请提供 name 或 parent_id')
        }
        const folder = serviceOf(ctx).folders.update(input.project_id, input.folder_id, {
          name: input.name, parentId: input.parent_id
        })
        runtimeOf(ctx).changed?.(input.project_id, folder.id)
        return ok({ folder: folderView(folder) })
      }
    }),
    confirmTool({
      name: 'paper_folder_delete',
      title: '删除文献文件夹',
      description: '在应用内确认后删除文件夹、子文件夹和这些目录的归类关系。保留项目文献、PDF 和笔记。',
      inputSchema: { project_id: projectId, folder_id: folderId },
      handler: (ctx, input) => {
        const preview = serviceOf(ctx).folders.deletionPreview(input.project_id, input.folder_id)
        const args = { project_id: input.project_id, folder_id: input.folder_id, expected_hash: preview.hash }
        const title = '删除文献文件夹「' + preview.name + '」'
        const impact = { folder_id: input.folder_id, folder_count: preview.folderCount, links: preview.links }
        const request = confirmationsOf(ctx).enqueue(ctx.principal, {
          tool: 'paper_folder_delete', args, argsHash: argsHash(args), projectId: input.project_id, traceId: ctx.traceId,
          title, impact, summary: `将删除 ${preview.folderCount} 个文件夹和 ${preview.links} 条归类关系，保留文献、PDF 和笔记。`
        })
        runtimeOf(ctx).confirmationQueued?.()
        return pending({ confirmation_id: request.id, expires_at: request.expiresAt, title, impact })
      }
    }),
    writeTool({
      name: 'paper_folder_file',
      title: '批量整理文献',
      description: 'add 保留其他归类，move 仅保留目标文件夹，remove 移除指定文件夹及子树中的归类。均保留项目文献。',
      inputSchema: {
        project_id: projectId, folder_id: folderId, paper_ids: paperIds, action: z.enum(['add', 'move', 'remove'])
      },
      handler: (ctx, input) => {
        const result = serviceOf(ctx).folders.file({
          projectId: input.project_id, folderId: input.folder_id, paperIds: input.paper_ids, action: input.action
        })
        runtimeOf(ctx).changed?.(input.project_id, input.folder_id)
        return ok(result)
      }
    }),
    readTool({
      name: 'paper_export_bibtex',
      title: '导出 BibTeX 文本',
      description: '按 paper_ids 或筛选条件返回全部匹配的 BibTeX 文本，两者互斥。均省略则导出整个项目。incomplete 是缺少元数据的条数。',
      inputSchema: bibFields,
      handler: (ctx, input) => {
        const { content, count, incomplete, citeKeys, incompleteIds } = bibtex(ctx, input)
        return ok({ bibtex: content, count, incomplete, cite_keys: citeKeys, incomplete_ids: incompleteIds }, content || '没有匹配的文献')
      }
    }),
    writeTool({
      name: 'paper_save_bibtex',
      title: '另存为 BibTeX 文件',
      description: '在桌面端选择 .bib 保存位置。按 paper_ids 或筛选条件导出，均省略则保存整个项目。无匹配项或取消时 saved 为 false。',
      inputSchema: bibFields,
      handler: async (ctx, input) => {
        const save = runtimeOf(ctx).saveBibTeX
        if (!save) throw appError(AppErrorCode.ExternalUnavailable, '桌面保存窗口不可用')
        const { content, count, incomplete } = bibtex(ctx, input)
        try {
          const saved = count > 0 && await save(content)
          return ok({ saved, count, incomplete })
        } catch {
          throw appError(AppErrorCode.ExternalUnavailable, '无法保存 BibTeX，请检查目标目录和写入权限')
        }
      }
    }),
    jobTool({
      name: 'paper_folder_import',
      title: '导入本地 PDF 文件夹',
      description: '在桌面端选择目录，递归导入 PDF 并保留目录树，按文件内容去重。用 job_get 查询进度和结果。',
      readOnly: false,
      inputSchema: { project_id: projectId, folder_id: folderId.optional().describe('导入到此文件夹下，默认项目根目录') },
      handler: async (ctx, input) => {
        const runtime = runtimeOf(ctx)
        const pick = runtime.pickFolder
        if (!pick) throw appError(AppErrorCode.ExternalUnavailable, '桌面目录选择窗口不可用')
        const service = runtime.service()
        const job = await submitJob(ctx, runtime, 'paper_folder_import', input.project_id, false, input,
          async ({ signal, progress }) => {
            progress(0, '等待选择目录')
            try {
              const report = await service.runMcpFolderImport(input.project_id, input.folder_id,
                (name) => pick(`MCP · 选择要导入到「${name}」的 PDF 目录及子目录`), progress, signal)
              if (!report) throw cancelled()
              return reportView(report)
            } catch (error) {
              // Filesystem errors may contain absolute paths outside the workspace.
              if (isAppError(error) || !(error instanceof Error && 'path' in error)) throw error
              throw appError(AppErrorCode.ExternalUnavailable, '无法读取所选目录，请检查目录或访问权限')
            } finally {
              runtime.changed?.(input.project_id, input.folder_id)
            }
          })
        return jobQueued({ job_id: job.jobId, poll_after_ms: 1000 })
      }
    }),
    jobTool({
      name: 'paper_import',
      title: '导入 Zotero 文献',
      description: '从 Zotero 导入条目或分类到项目并复制 PDF，按条目 key 去重。默认保留分类层级，可选递归。用 job_get 查询进度和结果。',
      readOnly: false,
      inputSchema: {
        project_id: projectId,
        library_id: z.string().optional().describe('文库 ID，默认 0'),
        folder_id: folderId.optional().describe('目标文献文件夹，默认项目根目录'),
        preserve_folders: z.boolean().optional().describe('保留 Zotero 分类为文献文件夹，默认 true'),
        collection_keys: z.array(z.string()).optional().describe('分类 key，与 item_keys 合并去重'),
        include_subcollections: z.boolean().optional().describe('包含子分类，默认 false'),
        item_keys: z.array(z.string()).optional().describe('条目 key'),
        attachment_choices: z.array(
          z.object({ item_key: z.string().min(1), attachment_key: z.string().min(1) })
        ).optional().describe('多 PDF 条目的附件选择'),
        copy_pdfs: z.boolean().optional().describe('是否复制 PDF（仅允许 true）')
      },
      handler: async (ctx, input) => {
        if (input.copy_pdfs === false) throw appError(AppErrorCode.InvalidArgument, 'copy_pdfs 只能为 true')
        const runtime = runtimeOf(ctx)
        const service = runtime.service()
        const job = await submitJob(ctx, runtime, 'paper_import', input.project_id, false, input,
          async ({ signal, progress }) => {
            progress(0, '读取 Zotero')
            try {
              const report = await service.runMcpImport(input.project_id, {
                libraryId: input.library_id ?? '0',
                folderId: input.folder_id,
                preserveFolders: input.preserve_folders ?? true,
                collectionKeys: input.collection_keys ?? [],
                includeSubcollections: input.include_subcollections === true,
                itemKeys: input.item_keys ?? [],
                attachmentChoices: Object.fromEntries(
                  (input.attachment_choices ?? []).map((choice) => [choice.item_key, choice.attachment_key])
                )
              }, progress, signal)
              return reportView(report)
            } finally {
              runtime.changed?.(input.project_id, input.folder_id)
            }
          })
        return jobQueued({ job_id: job.jobId, poll_after_ms: 1000 })
      }
    })
  ]
}
