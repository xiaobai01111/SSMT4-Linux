import { hasCredential } from './public-values.mjs'

const separator = '======================'
const buildName = /^(?:\d{9,12} +)?(?:(?:GE|UMU|ULWGL|Wine)-Proton|dwproton|Proton(?:-CachyOS)?)[ -]*(?:experimental|hotfix|v?\d{1,6}(?:[.-]\d{1,6}){0,4}(?:[-+]g[a-f\d]{7,40})?)$/i
const escapes = { '\\': '\\', "'": "'", '"': '"', a: '\x07', b: '\b', f: '\f', n: '\n', r: '\r', t: '\t', v: '\v' }

// Proton 使用 Python repr()；只识别引号内的字符串和 Python 会写出的转义。
// 不接受裸表达式、字符串拼接或越界码点；未知格式只产生 unknown。
const quoted = /[ \t]*(["'])((?:(?!\1)[^\\\x00-\x1f\x7f]|\\(?:[\\'"abfnrtv]|x[\da-fA-F]{2}|u[\da-fA-F]{4}|U(?:000[\da-fA-F]{5}|0010[\da-fA-F]{4})))*)\1/y
const listEnd = /^[ \t]*\][ \t]*$/
const comma = /^[ \t]*,/

export function isProtonBuild(text) { return buildName.test(text) }

function decodeArgument(text) {
  // 由 quoted 校验字符宽度；同一正则不能吞掉十六进制转义后紧随的普通字符。
  return text.replace(/\\(?:([\\'"abfnrtv])|x([\da-fA-F]{2})|u([\da-fA-F]{4})|U([\da-fA-F]{8}))/g,
    (_, short, byte, wide, unicode) => short ? escapes[short] : String.fromCodePoint(Number.parseInt(byte ?? wide ?? unicode, 16)))
}

function pythonArgv(text) {
  let rest = text.trimStart()
  if (rest[0] !== '[') return
  rest = rest.slice(1)
  const args = []
  // 单行已有字节上限；再限制列表元素数以匹配启动明细的检查边界。
  while (!listEnd.test(rest)) {
    quoted.lastIndex = 0
    const string = quoted.exec(rest)
    if (!string || args.length === 128) return
    args.push(decodeArgument(string[2]))
    rest = rest.slice(quoted.lastIndex)
    if (listEnd.test(rest)) break
    const delimiter = comma.exec(rest)
    if (!delimiter) return
    rest = rest.slice(delimiter[0].length)
  }
  return args
}

function report(item, message, fields) {
  return { module: 'runtime.proton.launch', event: 'proton_report', level: 'INFO',
    message, fields: { item, ...fields } }
}

function reportBuild(line, isPrivate) {
  const build = line.slice(8)
  // 只有可辨认的构建标记才是版本证据。
  if (!isProtonBuild(build) || isPrivate(build)) return null
  return report('build', `Proton: ${build}`, { reportedBuild: build })
}

function compareCommand(value, windowsArgv) {
  const args = pythonArgv(value)
  if (!args || !windowsArgv) return 'unknown'
  if (args.length !== windowsArgv.length) return 'different'
  return args.every((arg, index) => arg === windowsArgv[index]) ? 'match' : 'different'
}

function compareField(item, value, { env, windowsArgv }) {
  if (item === 'command') return compareCommand(value, windowsArgv)
  // 聚合文件按行写自由文本，无法无歧义地核对含物理换行的交付值。
  if (/[\r\n]/.test(env[item] ?? '')) return 'unknown'
  return value === env[item] ? 'match' : 'different'
}

// 重复的同名头部字段不覆盖首个自报；不比较没有命中的字段。
function readField(line, seen) {
  const header = /^(Command|Effective (?:WINEDEBUG|WINEDLLOVERRIDES)): /.exec(line)
  if (!header) return
  const item = header[1] === 'Command' ? 'command' : header[1].slice(10)
  if (seen.has(item)) return
  seen.add(item)
  return [item, line.slice(header[0].length)]
}

// 只识别受管聚合文件可确定为本次的新头部，不搜索正文或任何后续分隔符。
export function protonHeader(plan, isPrivate = hasCredential) {
  let lineNumber = 0, ended = false
  const seen = new Set()
  return (line, visible, terminated) => {
    if (ended) return
    const number = ++lineNumber
    if (number === 1) {
      ended = !visible || !terminated || line !== separator
      return ended ? undefined : null
    }
    if (number === 2) {
      ended = !line.startsWith('Proton: ')
      if (ended) return
      return visible && terminated ? reportBuild(line, isPrivate) : null
    }
    // 两道边界缺一不可：只允许从文件开头进入头部，也不给异常头部无限行数。
    if (line === separator) { ended = true; return null }
    if (number > 32) { ended = true; return }
    const field = readField(line, seen)
    if (!field) return null
    const [item, value] = field
    const comparison = visible && terminated && !line.includes('\ufffd') ? compareField(item, value, plan) : 'unknown'
    return report(item, `Proton 启动自报：${item} ${comparison}`, { comparison })
  }
}
