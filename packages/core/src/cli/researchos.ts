#!/usr/bin/env node
import { closeSync, openSync, rmSync, writeFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { CliError, LocalClient, type Data } from './client'
import { argumentsFor, commandName, help, overview, parseFlags, toolName } from './commands'
import { runWriting } from './writing'

function projectFields(result: Data, fields: string[]): Data {
  const select = (item: Data) => Object.fromEntries(fields.filter((f) => Object.hasOwn(item, f)).map((f) => [f, item[f]]))
  const rows = ['items', 'folders', 'results', 'projects', 'rows', 'jobs'].find((key) => Array.isArray(result[key]))
  if (!rows) return select(result)
  return { ...result, [rows]: (result[rows] as Data[]).map(select) }
}

function tree(rows: Data[]) {
  const children = new Map<unknown, Data[]>()
  for (const row of rows) {
    const bucket = children.get(row.parent_id) ?? []
    bucket.push(row)
    children.set(row.parent_id, bucket)
  }
  const lines: string[] = []
  const seen = new Set<unknown>()
  const visit = (id: unknown, prefix: string) => {
    for (const row of children.get(id) ?? []) {
      if (seen.has(row.folder_id)) continue
      seen.add(row.folder_id)
      lines.push(`${prefix}${row.name} (${row.count})  ${row.folder_id}`)
      visit(row.folder_id, prefix + '  ')
    }
  }
  visit(null, '')
  return lines.join('\n')
}

function chartBody(payload: Data): string | Buffer | undefined {
  if (typeof payload.content !== 'string') return
  if (payload.format !== 'pdf') return payload.content
  const pdf = Buffer.from(payload.content, 'base64')
  if (payload.encoding !== 'base64' || !pdf.subarray(0, 5).equals(Buffer.from('%PDF-'))) {
    throw new CliError('未收到有效的 PDF 数据', 'INVALID_EXPORT')
  }
  return pdf
}

function exportBody(name: string, result: Data): string | Buffer | undefined {
  if (name === 'paper_export_bibtex' && typeof result.bibtex === 'string') return result.bibtex
  if (name === 'project_provenance' && typeof result.markdown === 'string') return result.markdown
  if (name === 'experiment_compare_table' && typeof result.table === 'string') return result.table
  if (name === 'experiment_statistics_export') return chartBody(result)
  if (name === 'job_get' && result.tool === 'experiment_series_export') {
    const payload = result.result as Data | undefined
    if (payload) return chartBody(payload)
  }
  return undefined
}

async function waitForSeries(connection: LocalClient, jobId: string): Promise<Data> {
  const until = Date.now() + 120000
  while (Date.now() < until) {
    const job = await connection.call('job_get', { job_id: jobId })
    if (job.state === 'succeeded') return job
    if (job.state === 'failed' || job.state === 'cancelled') {
      throw new CliError(String((job.error as Data)?.message ?? job.state) + ' · ' + jobId, 'JOB_FAILED')
    }
    await new Promise(resolve => setTimeout(resolve, 500))
  }
  throw new CliError('请继续查询 job get --job-id ' + jobId, 'JOB_PENDING')
}

export async function runCli(argv: string[]): Promise<string> {
  const flags = parseFlags(argv)
  const { parts, json, fields, out } = flags
  if (!parts.length || parts[0] === 'help') return overview
  if (parts[0] === 'writing') return runWriting(flags)
  const connection = new LocalClient(flags.port)
  await connection.connect()
  const tools = await connection.tools()
  const list = parts[0] === 'tools'
  const prefix = list ? parts[1] : parts[0]
  const search = parts[0] === 'paper' && parts[1] === 'search'
  if (search && parts.length > 3) throw new CliError('搜索词包含空格时请加引号')
  const target = toolName(search ? parts.slice(0, 2) : parts)
  const tool = tools.find((entry) => entry.name === target)
  if (list || (!tool && parts.length === 1 && parts[0] !== 'call')) {
    const matches = tools.filter(({ name }) => !prefix || name.startsWith(prefix) || commandName(name).startsWith(prefix))
    if (!matches.length) throw new CliError('无可用工具，请检查命令名和访问模式')
    if (list && flags.options.has('schemas')) {
      return JSON.stringify({ tools: matches.map(t => ({ ...t, command: commandName(t.name) })) })
    }
    return json ? JSON.stringify({ tools: matches.map((t) => t.name) })
      : matches.map((t) => list ? t.name : commandName(t.name)).join('\n')
  }
  if (!tool) throw new CliError('命令不可用，请检查命令名和 MCP 访问模式')
  if (flags.help) return help(tool, json, parts[0] === 'call')
  const args = argumentsFor(tool, flags)
  const key = args.idempotency_key as string | undefined
  if (out && key !== undefined) throw new CliError('--out 只适用于只读工具')
  const path = out ? resolve(out) : undefined
  // Reserve a new destination before the call. Never replace an existing file or link.
  const fd = path ? openSync(path, 'wx', 0o600) : undefined
  let written = false
  try {
    let result = await connection.call(tool.name, args)
    if (fd !== undefined && args.view === 'source' && !fields && ['note_get','idea_get'].includes(tool.name)) {
      const seen = new Set<string>()
      let version: unknown
      let bytes = 0
      while (true) {
        const doc = result.document as Data | undefined
        const current = doc?.body_hash ?? doc?.updated_at
        if (typeof doc?.source !== 'string' || typeof current !== 'string' || (version && version !== current)) {
          throw new CliError('文档版本已变更或格式不兼容', 'CONFLICT')
        }
        version = current
        bytes += Buffer.byteLength(doc.source)
        if (bytes > 5 * 1024 * 1024) throw new CliError('导出超过笔记大小限制')
        writeFileSync(fd, doc.source, 'utf8')
        if (!doc.truncated) break
        const cursor = doc.next_cursor
        if (!doc.source || typeof cursor !== 'string' || seen.has(cursor)) throw new CliError('无效的分页游标')
        seen.add(cursor)
        result = await connection.call(tool.name,{...args,cursor})
      }
      written = true
      return JSON.stringify({path,version,bytes})
    }
    let outputTool = tool.name
    if (fd !== undefined && tool.name === 'experiment_series_export' && typeof result.job_id === 'string') {
      result = await waitForSeries(connection, result.job_id)
      outputTool = 'job_get'
    }
    const data = fields ? projectFields(result, fields) : result
    if (key !== undefined) data.idempotency_key = key
    const bib = tool.name === 'paper_export_bibtex' && typeof result.bibtex === 'string'
    const body = fields && !bib ? undefined : exportBody(outputTool, result)
    if (fd !== undefined) {
      if (bib && result.count === 0) throw new CliError('没有匹配的文献，未生成文件', 'EMPTY_EXPORT')
      if (outputTool === 'job_get' && result.tool === 'experiment_series_export' && !fields && body === undefined) {
        throw new CliError('序列导出尚未成功，当前状态 ' + result.state, 'JOB_NOT_READY')
      }
      writeFileSync(fd, body ?? JSON.stringify(data), 'utf8')
      written = true
      return JSON.stringify({ path, job_id: result.job_id, count: result.count ?? (Array.isArray(data.items) ? data.items.length : undefined),
        incomplete: result.incomplete, next_cursor: result.next_cursor })
    }
    if (!json && !fields && typeof body === 'string') return body
    if (!json && !fields && tool.name === 'paper_folder_list') return tree(result.folders as Data[])
    return JSON.stringify(data, null, json ? undefined : 2)
  } catch (error) {
    if (key === undefined) throw error
    throw new CliError(error instanceof Error ? error.message : String(error),
      error instanceof CliError ? error.code : 'CALL_FAILED', key)
  } finally {
    if (fd !== undefined) {
      closeSync(fd)
      if (!written && path) rmSync(path, { force: true })
    }
  }
}

if (require.main === module) {
  const argv = process.argv.slice(2)
  runCli(argv).then((output) => {
    process.stdout.write(output.endsWith('\n') ? output : output + '\n')
  }).catch((error: Error) => {
    const code = error instanceof CliError ? error.code : 'CLI_ERROR'
    const key = error instanceof CliError ? error.key : undefined
    console.error(argv.includes('--json') ? JSON.stringify({ code, message: error.message, idempotency_key: key })
      : [code, error.message, key ? '--key ' + key : ''].join(' ').trim())
    process.exitCode = 1
  })
}
