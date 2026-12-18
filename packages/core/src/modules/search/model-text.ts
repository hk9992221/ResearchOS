/**
 * Only model inputs pass through this function. The index, keyword retrieval,
 * snippets and locators retain their original text.
 *
 * Quoted paths can contain spaces. For an unquoted filename such as
 * "C:/Program Files/data.csv", accept a path-like continuation until its
 * filename ends, while leaving standalone DOI and relative search terms alone.
 */
const replacement = '[local path]'
const publicUrl = /\b(?!file:)[a-z][a-z\d+.-]+:\/\/[^\s"'\x60<>{}()[\]]+/giu
const quotedPath = /(["'\x60])(?:file:\/{2,3}|[a-z]:[\\/]|[\\/]{2}|\/|\\(?=[^\s\\/]+[\\/]))(?:(?!\1)[^\r\n])*?\1/giu
const barePath = /(^|[^\p{L}\p{N}_.~\-\\/])((?:file:\/{2,3}|[a-z]:[\\/]|[\\/]{2}|\/|\\(?=[^\s\\/]+[\\/]))[^\s"'\x60<>{}()[\]|]+)/giu
const nextWord = /^[ \t]+([^\s"'\x60<>{}()[\]|]+)/
const fileEnding = /\.[\p{L}\p{N}_-]{1,16}[,;.!?]*$/u

function endOfPath(text: string, start: number, first: string): number {
  let end = start
  let last = first
  while (!fileEnding.test(last)) {
    const next = nextWord.exec(text.slice(end))
    const word = next?.[1]
    if (!word || /^(?:[\\/]|\.{1,2}[\\/]|[a-z]:[\\/]|10\.\d+\/)/iu.test(word)) break
    // Explicit relative references (and normal forward-slash terms) remain
    // independently searchable. A following directory with a capitalized
    // name or a backslash can be part of an unquoted spaced pathname.
    if (!/[\\/]/.test(word) || (!/^[A-Z]/.test(word) && !word.includes('\\'))) break
    end += next![0].length
    last = word
  }
  return end
}

function redactPaths(text: string): string {
  const quoted = text.replace(quotedPath, (_match, quote: string) => quote + replacement + quote)
  let output = ''
  let offset = 0
  for (const match of quoted.matchAll(barePath)) {
    const start = match.index
    if (start < offset) continue
    output += quoted.slice(offset, start) + match[1] + replacement
    offset = endOfPath(quoted, start + match[0].length, match[2] ?? '')
  }
  return output + quoted.slice(offset)
}

/** Strip absolute filesystem paths before sending research text to a model. */
export function sanitizeModelText(text: string): string {
  let output = ''
  let offset = 0
  for (const match of text.matchAll(publicUrl)) {
    const start = match.index
    output += redactPaths(text.slice(offset, start))
    // Keep ordinary scheme URLs, while removing a local path embedded in a
    // query-string value.
    const url = match[0]
    const queryAt = url.indexOf('?')
    if (queryAt < 0) output += url
    else output += url.slice(0, queryAt + 1) + redactPaths(url.slice(queryAt + 1))
    offset = start + url.length
  }
  return output + redactPaths(text.slice(offset))
}
