import { randomUUID } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { CliError, type Data, type Schema, type Tool } from './client'

const shortcuts = new Map([
  ['status', 'server_status'], ['folder tree', 'paper_folder_list'], ['paper bibtex', 'paper_export_bibtex'],
  ['paper search', 'paper_list']
])
export function commandName(name: string): string {
  if (name === 'paper_list') return 'paper list'
  for (const [command, tool] of shortcuts) if (tool === name) return command
  return name.replace(/^paper_folder_/, 'folder_').replace('_', ' ').replaceAll('_', '-')
}

export function toolName(parts: string[]): string {
  if (parts[0] === 'call') return parts.length === 2 ? parts[1]! : ''
  if (parts.length === 2 && (parts[0] === 'note' || parts[0] === 'idea')) {
    if (parts[1] === 'read') return parts[0] + '_get'
    if (parts[1] === 'edit') return parts[0] === 'note' ? 'note_save_body' : 'idea_update'
  }
  return shortcuts.get(parts.join(' ')) ?? parts.join('_').replaceAll('-', '_').replace(/^folder_/, 'paper_folder_')
}

export const overview = [
  'researchos status | tools [分组] | <分组> --help | <命令> --help',
  'researchos project list --limit 10 --fields id,name --json',
  'researchos dashboard tasks --group upcoming --json',
  'researchos project resume --project ID --json',
  'researchos search --scope global --query "Transformer" --json',
  'researchos note read --project P --note-id N --query TEXT --max-chars 600',
  'researchos idea read --project P --idea-id I --view outline',
  'researchos tools note --json',
  'researchos backup status --json',
  'researchos paper search "Transformer" --project ID',
  'researchos folder tree --project ID',
  'researchos paper bibtex --project ID --ids ID1 ID2 --out refs.bib',
  'researchos literature matrix-suggest --project ID --ids ID1 ID2 --language zh --json',
  'researchos call TOOL --args JSON | --input 文件或 -',
  'researchos writing --help',
  '用 --port 选择本地 MCP 端口。--key 指定写入幂等键，重试时复用。'
].join('\n')

const aliases: Record<string, string> = {
  project_id: 'project', paper_ids: 'ids', folder_id: 'folder', idempotency_key: 'key', fields: 'tool-fields', q: 'query'
}

const pageSize = 10

export function help(tool: Tool, json = false, raw = false) {
  const props = { ...tool.inputSchema.properties }
  if (props.limit && !raw) {
    const max = props.limit.maximum
    props.limit = { ...props.limit, description: `每页条数，默认 ${pageSize}` + (max ? '，上限 ' + max : '') }
  }
  let description = tool.description
  if (!raw && props.view && ['note_get','idea_get'].includes(tool.name)) {
    description += ' 用 read 读取摘要，--query 筛选文字，--view source --out FILE 分页导出源码。'
  }
  if (!raw && (props.body_html || props.description_html)) {
    description += ' --format html --file FILE|- 可搭配 --css-file FILE。'
    if (props.edits) description += ' edit 命令可用 --block-id ID --old TEXT --new TEXT 及原版本局部修改。'
  }
  if (['report_create', 'report_update'].includes(tool.name) && props.content_md) {
    description += ' CLI 可用 --file FILE 或 --file - 读取 Markdown 正文。'
  }
  if (tool.name === 'paper_import_bibliography') description += ' CLI 可用 --file FILE 替代 --text。'
  if (tool.name === 'paper_export_bibtex' || tool.name === 'paper_save_bibtex') {
    description = (tool.name === 'paper_export_bibtex' ? '返回 BibTeX 文本，--out 可写入新文件。' : '在桌面选择 .bib 保存位置。') +
      '选择 --ids ID...、--folder ID、--unfiled 或筛选条件。导出整个项目需指定 --all。'
  }
  if (json) return JSON.stringify({ ...tool, description, inputSchema: { ...tool.inputSchema, properties: props } })
  const lines = ['researchos ' + commandName(tool.name), description]
  for (const [key, prop] of Object.entries(props)) {
    const name = aliases[key] ?? key.replaceAll('_', '-')
    const required = key !== 'idempotency_key' && tool.inputSchema.required?.includes(key)
    const type = prop.enum?.join('|') ?? prop.type ?? prop.anyOf?.map((p) => p.type).join('|') ?? 'JSON'
    lines.push(`  --${name}${required ? '*' : ''} <${type}> ${key === 'idempotency_key' ? '默认自动生成，重试时复用' : prop.description ?? ''}`)
  }
  lines.push('* 必填    --args JSON    --input FILE|-    --fields a,b    --json' +
    (tool.inputSchema.properties.idempotency_key ? '' : '    --out FILE'))
  return lines.join('\n')
}

export interface Flags {
  parts: string[]
  options: Map<string, string[]>
  json: boolean
  help: boolean
  port?: string
  fields?: string[]
  out?: string
}

export function parseFlags(argv: string[]): Flags {
  const parts: string[] = []
  const options = new Map<string, string[]>()
  const result: Flags = { parts, options, json: false, help: false }
  for (let i = 0; i < argv.length; i++) {
    const value = argv[i]!
    if (value === '--json') { result.json = true; continue }
    if (value === '--help' || value === '-h') { result.help = true; continue }
    if (!value.startsWith('--')) {
      if (options.size > 0 && !(options.size === 1 && options.has('port'))) throw new CliError('多余的参数 ' + value)
      parts.push(value)
      continue
    }
    const [name, inline] = value.slice(2).split(/=(.*)/s)
    if (!name || options.has(name)) throw new CliError('无效或重复参数 ' + value)
    const values: string[] = []
    if (inline !== undefined) values.push(inline)
    else if (name !== 'all' && name !== 'unfiled') {
      while (i + 1 < argv.length && !argv[i + 1]!.startsWith('--') && argv[i + 1] !== '-h') {
        values.push(argv[++i]!)
        if (name !== 'ids') break
      }
    }
    options.set(name, values)
  }
  for (const field of ['port', 'fields', 'out'] as const) {
    const values = options.get(field)
    if (!values) continue
    const value = values[0]
    if (!value?.trim()) throw new CliError('--' + field + ' 需要参数')
    if (field === 'fields') {
      result.fields = value.split(',').map((key) => key.trim())
      if (!result.fields.every(Boolean)) throw new CliError('--fields 需要字段名')
    } else result[field] = value
    options.delete(field)
  }
  return result
}

function typed(prop: Schema, value: string | undefined, name: string): unknown {
  if (prop.anyOf) {
    const variants = prop.anyOf
    if (value === 'null' && variants.some(v => v.type === 'null')) return null
    const choices = variants.filter(v => v.type !== 'null')
    if (choices.length === 1) return typed(choices[0]!, value, name)
    if (variants.some(v => v.type === 'boolean') && (value === undefined || value === 'true' || value === 'false')) {
      return typed({ type: 'boolean' }, value, name)
    }
    if (value && /^[\[{]/.test(value.trim()) && variants.some(v => v.type === 'object' || v.type === 'array')) {
      return JSON.parse(value)
    }
  }
  if (prop.type === 'boolean') {
    if (value === undefined || value === 'true') return true
    if (value === 'false') return false
    throw new CliError('--' + name + ' 需要 true 或 false')
  }
  if (value === undefined) throw new CliError('--' + name + ' 需要参数')
  if (prop.type === 'integer' || prop.type === 'number') {
    const n = Number(value)
    if (!value.trim() || !Number.isFinite(n) || (prop.type === 'integer' && !Number.isSafeInteger(n))) {
      throw new CliError('--' + name + ' 需要有效数字')
    }
    return n
  }
  if (prop.type === 'object' || prop.type === 'array') return JSON.parse(value)
  return value
}

export function argumentsFor(tool: Tool, flags: Flags): Data {
  const { parts } = flags
  const options = new Map(flags.options)
  const backup = tool.name.startsWith('backup_')
  const props = tool.inputSchema.properties
  const args: Data = Object.create(null)
  const add = (key: string, value: unknown) => {
    if (!Object.hasOwn(props, key)) throw new CliError(backup ? '备份输入包含未知参数' : '不支持参数 ' + key)
    if (Object.hasOwn(args, key)) throw new CliError('重复参数 ' + key)
    args[key] = value
  }
  if (parts[0] === 'note' || parts[0] === 'idea') {
    const htmlField = parts[0] === 'note' ? 'body_html' : 'description_html'
    if (parts[1] === 'read' && !props.view) throw new CliError('请升级桌面端以支持按段读取')
    if (parts[1] === 'edit') {
      if (!props.edits) throw new CliError('请升级桌面端以支持局部编辑')
      const value = (key: string) => options.get(key)?.[0]
      if (!value('block-id') || !value('old') || value('new') === undefined) {
        throw new CliError('edit 需要 --block-id、--old 和 --new')
      }
      add('edits',[{block_id:value('block-id'),old_string:value('old'),new_string:value('new')}])
      for (const key of ['block-id','old','new']) options.delete(key)
    }
    if (options.get('format')?.[0] === 'html' && props[htmlField]) {
      const file = options.get('file')?.[0]
      if (!file) throw new CliError('请用 --file FILE 或 --file - 指定 HTML')
      const load = (path:string) => new TextDecoder('utf-8',{fatal:true}).decode(readFileSync(path==='-'?0:path))
      add(htmlField,load(file))
      if (options.has('css-file')) {
        const css = options.get('css-file')?.[0]
        if (!css || css==='-') throw new CliError('请指定 CSS 文件')
        add('css_text',load(css))
      }
      for (const key of ['format','file','css-file']) options.delete(key)
    }
  }
  if (options.has('args') && options.has('input')) throw new CliError('--args 和 --input 只能用一个')
  if (parts[0] === 'paper' && parts[1] === 'search' && parts[2] !== undefined) add('q', parts[2])
  const bib = ['paper_export_bibtex', 'paper_save_bibtex'].includes(tool.name)
  for (const [name, values] of options) {
    const value = values[0]
    if (name === 'args' || name === 'input') {
      if (!value) throw new CliError('缺少 JSON 输入')
      if (name === 'args' && backup) throw new CliError('备份参数请使用 --input - 或本地文件')
      const text = name === 'input' ? readFileSync(value === '-' ? 0 : value, 'utf8') : value
      let data: unknown
      try { data = JSON.parse(text.replace(/^\uFEFF/, '')) }
      catch { throw new CliError('输入不是有效的 JSON 对象') }
      if (!data || typeof data !== 'object' || Array.isArray(data)) throw new CliError('参数需要 JSON 对象')
      for (const [key, entry] of Object.entries(data)) add(key, entry)
    } else if (name === 'file' && ['report_create', 'report_update'].includes(tool.name)) {
      if (!value) throw new CliError('--file 需要 Markdown 文件路径或 -')
      const body = readFileSync(value === '-' ? 0 : value, 'utf8').replace(/^\uFEFF/, '')
      if (!body.trim() || Buffer.byteLength(body) > 512 * 1024) throw new CliError('正文不能为空或超过 512 KiB')
      add('content_md', body)
    } else if (name === 'file' && tool.name === 'paper_import_bibliography') {
      if (!value) throw new CliError('--file 需要书目文件路径')
      add('text', readFileSync(value === '-' ? 0 : value, 'utf8'))
    } else if (name === 'ids' && props.paper_ids) {
      if (value?.trim().startsWith('[') && values.length === 1) {
        add('paper_ids', JSON.parse(value))
        continue
      }
      const ids = values.flatMap((id) => id.split(',')).map((id) => id.trim())
      if (!ids.length || !ids.every(Boolean)) throw new CliError('--ids 需要文献 ID')
      add('paper_ids', ids)
    } else if (name === 'unfiled' && !values.length) add('folder_id', null)
    else if (name === 'all' && bib && !values.length) continue
    else {
      if (backup && (name === 'recovery' || name === 'remote')) {
        throw new CliError('请用 --input - 提供备份连接信息，避免密钥出现在命令行')
      }
      const key = Object.keys(aliases).find((field) => aliases[field] === name && Object.hasOwn(props, field))
        ?? name.replaceAll('-', '_')
      if (!Object.hasOwn(props, key) || name === 'all') throw new CliError('不支持参数 --' + name)
      add(key, typed(props[key]!, value, name))
    }
  }
  if (bib) {
    const scope = Object.keys(args).filter((key) => key !== 'project_id' && key !== 'idempotency_key')
    const invalidScope = options.has('all') ? scope.length > 0 : scope.length === 0
    if (invalidScope ||
        ('paper_ids' in args && (scope.length > 1 || !Array.isArray(args.paper_ids) || !args.paper_ids.length)) ||
        ('q' in args && !String(args.q).trim())) {
      throw new CliError('请单独指定 --ids、筛选条件或 --all 明确导出范围')
    }
  }
  if ((parts[0] === 'note' || parts[0] === 'idea') && parts[1] === 'read') {
    args.view ??= args.query || args.block_id ? 'text' : 'summary'
    if (args.view === 'source' && (!flags.out || flags.fields || args.cursor)) {
      throw new CliError('请用 --view source --out FILE 导出完整源码')
    }
  }
  if (props.limit && args.limit === undefined && parts[0] !== 'call') args.limit = pageSize
  if (props.idempotency_key && args.idempotency_key === undefined) args.idempotency_key = randomUUID()
  for (const key of tool.inputSchema.required ?? []) {
    if (!Object.hasOwn(args, key)) throw new CliError('缺少参数 ' + key + '，请查看 --help')
  }
  return args
}
