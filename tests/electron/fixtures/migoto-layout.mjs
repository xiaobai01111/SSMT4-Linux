import { lstatSync } from 'node:fs'
import { mkdir } from 'node:fs/promises'
import { basename, dirname } from 'node:path'
import { LaunchError, runtimeQuery } from './native.mjs'

// 缺项与已有的链接分别处理，不能对悬空链接执行创建或覆盖。
export const entryAt = path => lstatSync(path, { throwIfNoEntry: false })

export async function folder(path, create = false) {
  // 其他游戏可同时创建公共根；mkdir 之后仍检查最终路径不是链接。
  try {
    if (create) await mkdir(path, { recursive: true, mode: 0o700 })
    if (entryAt(path)?.isDirectory()) return
  } catch (cause) {
    throw new LaunchError(`无法准备 3DMigoto 目录：${path}`, { cause })
  }
  throw new LaunchError(`3DMigoto 需要真实目录：${path}`)
}

// 布局与依赖检查均由宿主根据安装任务和工作区协议解析。
export function migotoPaths(dataDir, taskId, workspace = 'dx11') {
  return runtimeQuery('migoto-files', { kind: 'layout', dataDir, taskId, workspace })
}

export async function checkDx11Files(paths, { importer }, kind) {
  const dataDir = paths && dirname(paths.root)
  const taskId = paths && basename(paths.task)
  return runtimeQuery('dx11-check', { dataDir, taskId, importer, kind })
}

export function prepareMigotoFiles(paths, importer) {
  // 前置脚本运行完后复核副本。工作器只有读取权限，不能自动重新部署。
  return checkDx11Files(paths, { importer }, 'launch')
}

// 工作器只将宿主选定的目录名交给挂载工具。
export async function hiddenModFolders(mods) {
  return runtimeQuery('migoto-files', { kind: 'hidden', source: mods })
}
