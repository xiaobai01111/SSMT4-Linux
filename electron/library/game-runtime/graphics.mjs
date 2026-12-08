import { constants } from 'node:fs'
import { copyFile, cp, mkdtemp, readdir, realpath, rm, unlink } from 'node:fs/promises'
import { basename, dirname, join, relative } from 'node:path'
import { LaunchError } from './environment.mjs'
import { isFile, isPe64 } from './options.mjs'

const architectures = [
  { name: 'x86_64-windows', lib: 'lib64', pattern: /^(?:x64|x86_64|amd64|win64|x86_64-windows)$/i },
  { name: 'i386-windows', lib: 'lib', pattern: /^(?:x32|x86|i386|win32|i386-windows)$/i },
]
const layers = {
  dxvk: { folder: 'dxvk', primary: 'dxgi.dll', dlls: ['d3d8.dll', 'd3d9.dll', 'd3d10.dll', 'd3d10_1.dll', 'd3d10core.dll', 'd3d11.dll', 'dxgi.dll'] },
  vkd3d: { folder: 'vkd3d-proton', primary: 'd3d12.dll', dlls: ['d3d12.dll', 'd3d12core.dll'] },
}

async function packageFiles(root, dlls) {
  // 归档布局因发行版而异，两个架构不能通过同名文件互相替代。
  const entries = await readdir(root, { withFileTypes: true, recursive: true })
  return entries.filter(entry => entry.isFile() && dlls.includes(entry.name.toLowerCase()))
    .map(entry => join(entry.parentPath, entry.name)).sort()
}

async function bundledDirectory(proton, layer, arch) {
  // 新版 Proton 把两个 PE 架构放在同一个 lib 树下；旧版分别使用 lib64 与 lib。
  for (const root of ['files', 'dist']) {
    const wine = join(proton, root, 'lib/wine')
    const current = join(wine, layer.folder, arch.name)
    if (await isFile(join(current, layer.primary))) return current
    const legacy = join(proton, root, arch.lib, 'wine', layer.folder)
    if (await isFile(join(legacy, layer.primary))) return legacy
  }
}

export async function bundledGraphicsPath(proton, kind) {
  // 参数占位符指向包含本机位数 DLL 的内置目录，老版布局同样参与解析。
  return bundledDirectory(proton, layers[kind], architectures[0])
}

export async function wine64Path(proton, dlls) {
  // 同一工具树先查新版架构目录，再查旧版混合目录；files 的候选均优先于 dist。
  for (const root of ['files/lib', 'files/lib64', 'dist/lib', 'dist/lib64']) {
    const wine = join(proton, root, 'wine')
    const modern = join(wine, 'x86_64-windows')
    if (await hasPe64(modern, dlls)) return modern
    if (await hasPe64(wine, dlls)) return wine
  }
  throw new LaunchError('所选 Proton 缺少可读取的 64 位 Wine 组件：' + dlls.join('、'))
}

async function hasPe64(directory, dlls) {
  // 同一目录须包含全部所需的 64 位组件，不能跨布局拼凑一套 Wine。
  for (const dll of dlls) {
    const path = join(directory, dll)
    if (!await isFile(path) || !await isPe64(path)) return false
  }
  return true
}

async function replaceDll(source, target) {
  // 即使原包的 DLL 是链接，也只能替换私有工具树里的目录项。
  await unlink(target)
  await copyFile(source, target, constants.COPYFILE_EXCL)
}

function sourceDll(files, dll, arch) {
  const matches = files.filter(path => basename(path).toLowerCase() === dll &&
    dirname(path).split('/').some(part => arch.pattern.test(part)))
  if (matches.length > 1) throw new LaunchError('图形组件包含多个同架构的同名 DLL。')
  return matches[0]
}

async function replacementSet(selection, arch) {
  const { proton, layer, files } = selection
  const bundled = await bundledDirectory(proton, layer, arch)
  if (!bundled) return []
  const real = await realpath(bundled)
  if (!real.startsWith(proton + '/')) throw new LaunchError('Proton 的图形组件目录指向外部位置。')
  const copies = []
  // 同一构建可能只提供 64 位 DLL；找不到的架构继续使用 Proton 内置文件。
  for (const dll of layer.dlls) {
    const target = join(real, dll)
    if (!await isFile(target)) continue
    const source = files ? sourceDll(files, dll, arch) : await builtinDll(real, arch, dll)
    if (source) copies.push({ source, target })
  }
  return copies
}

async function builtinDll(layerPath, arch, dll) {
  // 关闭 VKD3D 时用 Proton 自己的 Wine DLL 替换翻译层，DXVK 及共享 DXGI 仍可使用。
  const parts = layerPath.split('/')
  const wine = parts.slice(0, parts.lastIndexOf('wine') + 1).join('/')
  for (const path of [join(wine, arch.name, dll), join(wine, dll)]) {
    if (await isFile(path)) return path
  }
  // 旧版 Wine 可能没有独立的 Core；替换为同一 Wine DLL，避免仍暴露被停用的翻译层。
  if (dll === 'd3d12core.dll') return builtinDll(layerPath, arch, 'd3d12.dll')
  throw new LaunchError('当前 Proton 缺少用于关闭 VKD3D 的 Wine 组件。')
}

async function overlayLayers(proton, kind, selection) {
  const layer = layers[kind]
  const files = selection.path ? await packageFiles(selection.path, layer.dlls) : null
  const sets = await Promise.all(architectures.map(arch => replacementSet({ proton, layer, files }, arch)))
  if (sets.every(set => !set.length)) throw new LaunchError('所选图形组件的 DLL 布局与当前 Proton 不兼容。')
  return sets
}

export async function verifyGraphicsLayer(proton, kind, selection) {
  const required = kind === 'dxvk' ? ['d3d11.dll', 'dxgi.dll'] : layers.vkd3d.dlls
  if (!selection) {
    const directory = await bundledGraphicsPath(proton, kind)
    if (directory && await hasPe64(directory, required)) return directory
    throw new LaunchError('所选 Proton 缺少可读取的内置 64 位图形组件：' + required.join('、'))
  }
  // 停用也要先验证替换布局，不能让检查接受启动时无法执行的替换。
  const [copies] = await overlayLayers(proton, kind, selection)
  if (selection.disabled) return
  // 启动会保留没有替换的 DLL；检查不能把此回退报告成所选 64 位版本可用。
  for (const dll of required) {
    const source = copies.find(copy => basename(copy.target) === dll)?.source
    if (!source || !await isPe64(source)) throw new LaunchError('所选图形组件缺少可替换的 64 位 DLL：' + dll)
  }
  return selection.path
}

async function overlay(proton, kind, selection) {
  const sets = await overlayLayers(proton, kind, selection)
  // 所有要写入的目标都核对后再修改副本，失败的半成品不会交给运行器。
  for (const copies of sets) {
    for (const { source, target } of copies) await replaceDll(source, target)
  }
}

export async function stageGraphics(proton, prefix, graphics) {
  if (!graphics.dxvk && !graphics.vkd3d) return { proton, cleanup: async () => {} }
  const fromTool = relative(proton, prefix)
  if (fromTool !== '..' && !fromTool.startsWith('../')) {
    throw new LaunchError('前缀目录须位于 Proton 安装目录之外。')
  }
  // Proton 每次可重建前缀 DLL。将选定的组件放入本次独占工具树，使其沿用原生安装流程。
  const temporary = await mkdtemp(join(prefix, '.ssmt4-proton-'))
  const staged = join(temporary, 'tool')
  const cleanup = () => rm(temporary, { force: true, recursive: true })
  try {
    // 本地文件系统支持时使用写时复制；链接保持为链接，避免递归复制前缀映射的磁盘。
    await cp(proton, staged, { recursive: true, verbatimSymlinks: true, mode: constants.COPYFILE_FICLONE })
    if (graphics.dxvk) await overlay(staged, 'dxvk', graphics.dxvk)
    if (graphics.vkd3d) await overlay(staged, 'vkd3d', graphics.vkd3d)
    return { proton: staged, cleanup }
  } catch (error) {
    // 除本次创建的独占目录外，不清理同名历史目录或用户版 Proton。
    await cleanup()
    throw error
  }
}
