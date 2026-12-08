import { gameImportIssue } from './error'
import type { GameInstallStatus } from './install-status'
import type { GameLaunch, MigotoMode } from './launch'
import type { GameProfile } from './profile'
import type { MigotoSnapshot } from '../mods/migoto'

// 显示本次资源快照的具体导入器，而不是按游戏名称猜测运行库。
export function migotoImporterLabel(mode: MigotoMode, importer?: MigotoSnapshot['importers'][number]) {
  if (mode === 'zzmidx12') return 'ZZMIDX12 · DX12'
  if (mode === 'wwmi-dx12') return 'WWMI-DX12 · DX12'
  if (mode !== 'dx12') return importer?.name ? `${importer.name} · DX11` : 'DX11'
  if (importer?.dx12?.importer === 'projectbunny') return 'ProjectBunny · DX12'
  return importer?.dx12Status?.importer === 'wwmi-dx12-rt' ? 'WWMI-DX12-RT · DX12' : 'DX12'
}

export function isMigotoModeAvailable(mode: MigotoMode, importer: MigotoSnapshot['importers'][number]) {
  if (mode === 'zzmidx12') return importer.dx12?.adapter?.id === mode
  if (mode === 'wwmi-dx12') return Boolean(importer.wwmiDx12)
  return mode === 'dx11' || mode === 'dx12' && Boolean(importer.dx12)
}

// 游戏档案可能含有新版界面写入的字段；局部变更不得先用默认模型投影整份档案。
export function patchMigotoLaunch(record: Record<string, unknown> | GameProfile, patch: Partial<Pick<GameLaunch, 'migotoEnabled' | 'migotoMode'>>) {
  const launch = record.launch as Partial<GameLaunch> | undefined
  return { ...record, launch: { ...launch, ...patch } }
}

// 显示名、封面等信息不影响启动检测，也不阻断局部写入。
export function sameMigotoInputs(left: GameProfile, right: GameProfile) {
  return JSON.stringify(left.launch) === JSON.stringify(right.launch) && JSON.stringify(left.runtime) === JSON.stringify(right.runtime)
}

// 在线启动器只证明能运行官方程序，不为未登记的正文授予模组资格。
export function migotoTargetIssue(
  installed: GameInstallStatus['installed'] | undefined,
  imported: GameInstallStatus['imported'] | undefined,
  importerTaskId?: string,
) {
  if (installed?.online) {
    if (!installed.entryInPrefix) return
    if (!imported?.associated || imported.jobId !== installed.jobId) return 'game.launch.publisherBodyRequired'
    if (imported.state === 'ready' && imported.entry.trim()) return
    return gameImportIssue(imported.state) ?? 'game.launch.publisherBodyRequired'
  }
  // 独立导入的来源和模组工作区也必须属于同一个任务。
  if (!installed && imported && !imported.associated && imported.jobId === importerTaskId) {
    return gameImportIssue(imported.state)
  }
  return 'game.launch.migotoUnavailable'
}
