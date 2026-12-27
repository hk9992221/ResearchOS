import { existsSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

export type Data = Record<string, unknown>
export type Schema = {
  type?: string
  anyOf?: Schema[]
  items?: Schema
  description?: string
  enum?: string[]
  minimum?: number
  maximum?: number
}

export interface Tool {
  name: string
  description: string
  inputSchema: { properties: Record<string, Schema>; required?: string[] }
}

export class CliError extends Error {
  constructor(message: string, readonly code = 'INVALID_ARGUMENT', readonly key?: string) {
    super(message)
  }
}

function defaultPort(): string {
  if (process.env.RESEARCHOS_PORT) return process.env.RESEARCHOS_PORT
  const file = join(__dirname, 'port')
  return existsSync(file) ? readFileSync(file, 'utf8').trim() : '39217'
}

/** For the desktop's stateless JSON transport. Never forward a request outside loopback. */
export class LocalClient {
  private readonly url: string
  private requestId = 0
  private version = '2025-11-25'

  constructor(port = defaultPort()) {
    if (!/^\d{1,5}$/.test(port) || Number(port) < 1 || Number(port) > 65535) throw new CliError('无效的本机端口')
    this.url = 'http://127.0.0.1:' + port + '/mcp'
  }

  private async rpc(method: string, params: Data) {
    const notification = method.startsWith('notifications/')
    const id = notification ? undefined : ++this.requestId
    const body = JSON.stringify({ jsonrpc: '2.0', id, method, params })
    if (Buffer.byteLength(body) > 4 * 1024 * 1024) {
      throw new CliError('请求超过 4 MiB，请用桌面端导入或局部编辑', 'PAYLOAD_TOO_LARGE')
    }
    const response = await fetch(this.url, {
      method: 'POST', redirect: 'error', signal: AbortSignal.timeout(method === 'tools/call' ? 120000 : 10000),
      headers: {
        'Content-Type': 'application/json', Accept: 'application/json, text/event-stream',
        'MCP-Protocol-Version': this.version
      },
      body
    }).catch((cause: Error) => {
      throw new CliError(`无法访问 ${this.url}，请打开 ResearchOS 工作区并启用本地 MCP HTTP 服务。${cause.message}`, 'CONNECTION_FAILED')
    })
    if (!response.ok) throw new CliError('ResearchOS HTTP ' + response.status, 'HTTP_ERROR')
    if (notification) return {}
    const message = await response.json() as {
      id?: number; error?: { message: string; code: number }; result?: Data
    }
    if (message.error) throw new CliError(message.error.message, String(message.error.code))
    if (message.id !== id || !message.result) throw new CliError('MCP 响应无效', 'PROTOCOL_ERROR')
    return message.result
  }

  async connect() {
    const info = await this.rpc('initialize', {
      protocolVersion: this.version, capabilities: {}, clientInfo: { name: 'researchos-cli', version: '1' }
    })
    if ((info.serverInfo as Data)?.name !== 'researchos' || typeof info.protocolVersion !== 'string') {
      throw new CliError('当前端口未连接 ResearchOS', 'PROTOCOL_ERROR')
    }
    this.version = info.protocolVersion
    await this.rpc('notifications/initialized', {})
  }

  async tools(): Promise<Tool[]> {
    const tools: Tool[] = []
    let cursor: string | undefined
    const seen = new Set<string>()
    do {
      const page = await this.rpc('tools/list', { cursor })
      if (!Array.isArray(page.tools)) throw new CliError('工具目录无效', 'PROTOCOL_ERROR')
      tools.push(...page.tools)
      cursor = typeof page.nextCursor === 'string' ? page.nextCursor : undefined
      if (cursor && seen.has(cursor)) throw new CliError('工具目录游标重复', 'PROTOCOL_ERROR')
      if (cursor) seen.add(cursor)
    } while (cursor)
    return tools
  }

  async call(name: string, args: Data): Promise<Data> {
    const reply = await this.rpc('tools/call', { name, arguments: args })
    const result = reply.structuredContent as Data | undefined
    const text = (reply.content as Array<{ text?: string }> | undefined)?.[0]?.text
    if (reply.isError) {
      throw new CliError(String(result?.message ?? text ?? 'MCP 调用失败'), String(result?.code ?? 'TOOL_ERROR'))
    }
    return result ?? { text }
  }
}
