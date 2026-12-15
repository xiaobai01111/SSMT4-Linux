import { defaultMode, loaderFor, loaderIds, type GameLaunch, type MigotoMode } from '../games/launch'
import { profileDefaults, readDesktopProfile } from '../games/profile'
import { isMigotoModeAvailable, migotoDeployed, migotoImporterLabel } from '../games/migoto'
import type { MigotoChange, MigotoSnapshot, ModWorkspace } from './migoto'

export const modManagement = { id: 'mod-management', label: 'settings.navigation.modManagement' } as const

// 同一个管理器可能管理多个独立模式，导航始终使用资源指定的顺序。
const sorted = [...loaderIds].sort((a, b) => loaderFor(a).order - loaderFor(b).order)
export const modManagers = Array.from(new Set(sorted.map(id => loaderFor(id).manager)), (id) => {
  const modes = sorted.filter(mode => loaderFor(mode).manager === id)
  return { id, label: loaderFor(modes[0]!).navigation, modes }
})

export type ModManager = typeof modManagers[number]
export type ModManagerLink = ModManager | typeof modManagement

export function managerForMode(mode: MigotoMode = defaultMode) {
  return modManagers.find(manager => manager.modes.some(item => item === mode))!
}

// 切换确认同时写明加载器和游戏导入器，避免只看到 GIMI 或 WWMI-DX12。
export function loaderLabel(mode: MigotoMode, entry: Importer) {
  const label = migotoImporterLabel(mode, entry)
  const { prefix } = loaderFor(mode)
  return prefix ? `${prefix} · ${label}` : label
}

// 停止登记的模式仍须能撤销。首次浏览优先选有能力声明的模式，不能用旧部署取得新部署资格。
export function managerModes(manager: ModManager, entry: MigotoSnapshot['importers'][number]) {
  const modes: readonly MigotoMode[] = manager.modes
  const available = modes.filter(mode => isMigotoModeAvailable(mode, entry))
  return [...available, ...modes.filter(mode => !available.includes(mode) && migotoDeployed(mode, entry))]
}

// 游戏列表的版本摘要反映启动档案，不限制可管理的目录和加载器。
function activeWorkspace(launch?: GameLaunch): ModWorkspace | undefined {
  if (!launch?.forceRenderer && !launch?.migotoEnabled) return
  return loaderFor(launch.migotoMode).workspace
}

type Importer = MigotoSnapshot['importers'][number]
export type ManagerScope = Map<string, { mode?: MigotoMode, workspace?: ModWorkspace }>

// 双版本游戏的档案用于摘要和默认加载器，不限制浏览其他版本的加载器。
export async function managerScope(snapshot: MigotoSnapshot): Promise<ManagerScope> {
  const entries = snapshot.importers.filter(item => item.gameName && (item.dx12Deployments?.length
    || item.capabilities?.some(capability => capability.mode !== defaultMode)))
  const rows = await Promise.all(entries.map(async ({ gameId, gameName }) => {
    const profile = await readDesktopProfile(gameId, profileDefaults(gameId, gameName ?? gameId))
    return [gameId, { mode: profile?.launch.migotoMode, workspace: activeWorkspace(profile?.launch) }] as const
  }))
  return new Map(rows)
}

// 只有没有指定游戏的入口才查找首个匹配项。旧的管理器收藏夹优先打开可操作的游戏，
// 相关游戏都已从清单撤下时，仍能按原管理器找到待撤销的历史部署。
export function firstManagerGame(snapshot: MigotoSnapshot, manager?: ModManager) {
  return snapshot.importers.find(entry => !manager || managerModes(manager, entry).length > 0)?.gameId
    ?? snapshot.retiredDeployments?.find(entry => !manager || managerForMode(entry.mode).id === manager.id)?.gameId
}

// 两个设置入口都要核对保存回执，避免把其他范围的快照当成已提交的结果。
export function verifyMigotoSave(snapshot: MigotoSnapshot, change: MigotoChange) {
  const saved = 'importer' in change ? snapshot.importers.find(entry => entry.id === change.importer) : undefined
  if ('enabled' in change ? snapshot.enabled !== change.enabled : !saved) {
    throw new Error('MIGOTO_SAVE_SCOPE_MISMATCH')
  }
  return saved
}
