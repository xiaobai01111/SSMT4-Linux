import { readdir, writeFile } from 'node:fs/promises'
import { basename, isAbsolute } from 'node:path'
import { LaunchError } from './environment.mjs'
import { configuredIni, readIni } from './migoto-ini-document.mjs'
import { disableRogue, iniPathConflict, openIniChild, openIniDirectory, withOwnedIni } from './migoto-ini-files.mjs'

function settings(options, target, resolution) {
  const { width, height } = resolution ?? {}
  // 只使用 GUI 提供的选项，不从包配置引入任意编辑指令。
  const system = { dll_initialization_delay: String(options.delay) }
  // 宿主未实测完整尺寸时，保留底包的退路值。
  if (Number.isSafeInteger(width) && Number.isSafeInteger(height) && width > 0 && height > 0) {
    Object.assign(system, { screen_width: String(width), screen_height: String(height) })
  }
  return {
    Logging: { calls: options.callLogging ? '1' : '0', debug: options.debugLogging ? '1' : '0', show_warnings: options.silentWarnings ? '0' : '1' },
    Hunting: { marking_actions: options.exportShaders ? 'clipboard hlsl asm regex' : 'clipboard', hunting: options.hunting ? '2' : '0' },
    ...(options.forceRendering && { Rendering: { texture_hash: '1', track_texture_updates: '1' } }),
    Loader: { target, loader: 'ssmt4-bridge.exe' },
    System: system,
  }
}

function wildcard(name, pattern) {
  if (pattern === '*.*') return true
  // Windows 的文件名排除规则只用 * 和 ?；回退至最近的 *，不执行用户提供的正则。
  let index = 0, cursor = 0, star = -1, retry = 0
  while (index < name.length) {
    if (pattern[cursor] === '*') {
      star = cursor++
      retry = index
      continue
    }
    if (pattern[cursor] === '?' || pattern[cursor] === name[index]) {
      index++
      cursor++
      continue
    }
    if (star === -1) return false
    cursor = star + 1
    index = ++retry
  }
  return /^\**$/.test(pattern.slice(cursor))
}

const excluded = (name, patterns) => patterns?.some(pattern => wildcard(name, pattern))

async function commentTriggers(file) {
  const ini = await readIni(file)
  // 旧扫描器在 LF 分行后检查前缀，不要求触发器是完整的键名。
  const content = ini.text.replace(/(^|\n)(?=[ \t\r]*checktextureoverride)/gi, '$1; ')
  return ini.save(content)
}

function wantedIni(name, patterns) {
  // ShaderFixes 不应用 Include，也不改写普通 INI 的触发器。
  if (!patterns) return name === 'd3dx.ini'
  return name.endsWith('.ini') && !excluded(name, patterns)
}

async function optimize(folder, patterns) {
  const entries = await readdir(folder.path, { withFileTypes: true })
  // 排除项仅匹配文件名和直接父目录，不会使扫描跳过整个子树。
  const skipFiles = excluded(basename(folder.display).toLowerCase(), patterns)
  for (const entry of entries) {
    const name = entry.name.toLowerCase()
    // DISABLED 与 .Mod 整棵子树都不访问。
    if (name === '.mod' || name.startsWith('disabled')) continue
    if (entry.isDirectory()) {
      await using subfolder = await openIniChild(folder, entry.name)
      await optimize(subfolder, patterns)
      continue
    }
    if (skipFiles || !wantedIni(name, patterns)) continue
    if (!entry.isFile()) throw iniPathConflict(`${folder.display}/${entry.name}`)
    const edit = name === 'd3dx.ini' ? file => disableRogue(file, entries) : commentTriggers
    await withOwnedIni(folder, entry.name, edit)
  }
}

async function optimizeGameIni(path, patterns) {
  // 只扫描任务的真实可启用目录，不沿 Importer/Mods 链接或进入游戏本体。
  await using game = await openIniDirectory(path)
  await using mods = await openIniChild(game, 'Mod', true)
  if (mods) await optimize(mods, patterns)
  await using shaders = await openIniChild(game, 'ShaderFixes', true)
  if (shaders) await optimize(shaders)
}

export async function prepareDx11Ini({ paths, output, importer, options, executable, resolution }) {
  const target = typeof executable === 'string' && isAbsolute(executable) ? basename(executable) : ''
  if (!/\.exe$/i.test(target) || /[\0\r\n\\]/.test(target)) {
    throw new LaunchError('3DMigoto 需要已登记的有效游戏程序。')
  }
  if (!Number.isInteger(options.delay) || options.delay < 0 || options.delay > 0x7fffffff) {
    throw new LaunchError('3DMigoto 启动延迟无效。')
  }
  // 配置模板保持不变，所选参数只写入本次会话的视图。
  await using base = await openIniDirectory(paths.importer)
  await withOwnedIni(base, 'd3dx.ini', async file => {
    const ini = await readIni(file)
    if (!ini.text.length) throw new LaunchError(`3DMigoto 导入器缺少非空的 d3dx.ini：${file.display}。`)
    const { content, patterns } = configuredIni(ini.text, settings(options, target, resolution))
    if (importer !== 'efmi') await optimizeGameIni(paths.game, patterns)
    return writeFile(output, ini.encode(content), { flag: 'wx', mode: 0o600 })
  })
}
