import { LaunchError } from './environment.mjs'
import { replaceIni } from './migoto-ini-files.mjs'

const trim = text => text.replace(/^[ \t\r\n]+|[ \t\r\n]+$/g, '')

export async function readIni(file) {
  const { handle, display } = file
  const bytes = await handle.readFile()
  // 只凭 BOM 识别 UTF-16；解码去掉 BOM 后，写回时单独恢复它。
  const encoding = bytes[0] === 255 && bytes[1] === 254 ? 'utf-16le'
    : bytes[0] === 254 && bytes[1] === 255 ? 'utf-16be' : 'utf-8'
  const bom = encoding !== 'utf-8' || (bytes[0] === 239 && bytes[1] === 187 && bytes[2] === 191) ? '\uFEFF' : ''
  let text
  try {
    text = new TextDecoder(encoding, { fatal: true }).decode(bytes)
  } catch (cause) {
    throw new LaunchError(`3DMigoto INI 无法按原编码读取：${display}。`, { cause })
  }
  // 不把带 NUL 的二进制或无标记 UTF-16 写成混合编码。
  if (text.includes('\0')) throw new LaunchError(`3DMigoto INI 的文本编码无法识别：${display}。`)
  const encode = content => {
    if (content === text) return bytes
    const result = Buffer.from(bom + content, encoding === 'utf-8' ? 'utf8' : 'utf16le')
    return encoding === 'utf-16be' ? result.swap16() : result
  }
  return { text, encode, save: content => content === text ? undefined : replaceIni(file, encode(content)) }
}

function firstSections(lines) {
  const sections = new Map()
  let previous
  for (const [index, line] of lines.entries()) {
    const header = /^[ \t\r]*\[([^\]]*)\]/.exec(line)
    if (!header) continue
    if (previous) previous.end = index
    const name = header[1].toLowerCase()
    // 配置编辑与 Include 读取均使用第一同名节，后续同名节原样保留。
    previous = sections.has(name) ? undefined : { start: index + 1, end: lines.length }
    if (previous) sections.set(name, previous)
  }
  return sections
}

function option(line) {
  // 旧编辑器以第一个等号分隔，不将分号当作行内注释。
  const source = trim(line)
  const separator = source.indexOf('=')
  if (separator < 0 || source.startsWith(';') || source.startsWith('#')) return
  const key = trim(source.slice(0, separator))
  return { key, name: key.toLowerCase(), value: trim(source.slice(separator + 1)) }
}

function exclusions(lines, include) {
  // 缺少显式排除模式时仍会由扫描器跳过 DISABLED 名称。
  if (!include) return []
  const values = new Map()
  // 旧编辑器按原始键的拼写保留最后一次赋值，大小写不同的拼写仍各自生效。
  for (let index = include.start; index < include.end; index++) {
    const entry = option(lines[index])
    if (entry?.name === 'exclude_recursive') values.set(entry.key, entry.value)
  }
  return [...values.values()].flatMap(value => value.split(';').map(pattern => pattern.trimStart().toLowerCase()))
}

function insertLines(document, index, additions) {
  const { lines, newline } = document
  if (index && !lines[index - 1].endsWith('\n')) lines[index - 1] += newline
  lines.splice(index, 0, ...additions.map(line => line + newline))
}

function updateSection(document, section, values) {
  const { lines } = document
  const pending = new Map(Object.entries(values))
  let changed = false
  for (let index = section.start; index < section.end && pending.size; index++) {
    const item = option(lines[index])
    if (!item) continue
    const value = pending.get(item.name)
    // 已有同值保持原行；删除待设置项后不会再改写后续同名键。
    if (!pending.delete(item.name) || value === item.value) continue
    lines[index] = `${item.key} = ${value}${/\r?\n$/.exec(lines[index])?.[0] ?? ''}`
    changed = true
  }
  if (!pending.size) return changed
  insertLines(document, section.end, [...pending].map(([key, value]) => `${key} = ${value}`))
  return true
}

export function configuredIni(text, desired) {
  // 把行尾包含在各行中；底包若混用 CRLF/LF，现有行也不必改写。
  const lines = text.match(/[^\n]*\n|[^\n]+$/g) ?? []
  const sections = firstSections(lines)
  const patterns = exclusions(lines, sections.get('include'))
  const document = { lines, newline: /\r?\n/.exec(text)?.[0] ?? '\n' }
  const groups = new Map(Object.keys(desired).map(name => [name.toLowerCase(), name]))
  let changed = false
  // 从后往前插入缺失键，已记录的其它节起止位置不随之移动。
  for (const [name, section] of [...sections].reverse()) {
    const group = groups.get(name)
    if (!group) continue
    changed = updateSection(document, section, desired[group]) || changed
  }
  for (const [name, group] of groups) {
    if (sections.has(name)) continue
    const additions = Object.entries(desired[group]).map(([key, value]) => `${key} = ${value}`)
    insertLines(document, lines.length, [`[${group}]`, ...additions])
    changed = true
  }
  // 未改变的模板无需重新拼接。
  return { content: changed ? lines.join('') : text, patterns }
}
