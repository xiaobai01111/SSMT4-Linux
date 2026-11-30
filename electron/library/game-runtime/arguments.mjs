import { LaunchError } from './environment.mjs'

// 只识别引号、参数分隔及有限的反斜杠转义；变量和 shell 元字符作为普通文本。
const token = /(?:'[^']*'|"(?:\\["\\]|[^"])*"|\\[\s'"\\]|[^\s'"])+/uy
const piece = /'([^']*)'|"((?:\\["\\]|[^"])*)"|\\([\s'"\\])|([^'"\\]+|\\)/gu
const placeholder = /\$\{(GAME_DIR|PREFIX|PROTON_DIR|DXVK_DIR|VKD3D_DIR)\}/g

function unquote(value) {
  // 引号用于划分参数，Windows 路径里的普通反斜杠仍须保留。
  return value.replace(piece, (_match, single, double, escaped, literal) =>
    single ?? double?.replace(/\\(["\\])/g, '$1') ?? escaped ?? literal)
}

export function parseArguments(source) {
  const args = []
  let marker = -1
  let text = source.trimStart()
  while (text) {
    // 黏性匹配只认参数开头，缺失引号不能靠跳过字符来继续解析。
    token.lastIndex = 0
    const match = token.exec(text)
    if (!match) throw new LaunchError('启动参数存在未闭合的引号。')
    const arg = unquote(match[0])
    // 引号解析后才识别标记；保存、预览和启动对包装器边界使用同一规则。
    if (arg === '%command%') {
      if (marker !== -1) throw new LaunchError('启动参数只能包含一个 %command%。')
      marker = args.length
    }
    args.push(arg)
    text = text.slice(token.lastIndex).trimStart()
  }
  return { args, marker }
}

export function gameArguments(source, paths) {
  const { args, marker } = parseArguments(source)
  // %command% 前是一组包装程序参数，后面的是游戏参数。两者都按字面传递。
  const expand = arg => arg.replace(placeholder, (_match, key) => {
    const path = paths[key]
    if (!path) throw new LaunchError('启动参数引用了当前未使用的运行环境目录。')
    return path
  })
  return { wrap: args.slice(0, Math.max(0, marker)).map(expand), args: args.slice(marker + 1).map(expand) }
}
