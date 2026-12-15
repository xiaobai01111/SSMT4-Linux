import { gameImportIssue } from './error'
import type { GameInstallStatus } from './installStatus'
import { loaderFor, loaderPolicy, statusFor, type MigotoMode } from './launch.ts'
import type { MigotoDependency, MigotoSnapshot } from '../mods/migoto'
import { runtimeField } from '../../shared/runtimeResource.ts'

type Importer = MigotoSnapshot['importers'][number]

// 只有宿主已投影的协议可以进入新部署或启用流程。显示状态不参与资格判断。
export function migotoCapability(mode: MigotoMode | undefined, importer: Importer) {
  return importer.capabilities?.find(capability => capability.mode === mode)
}

export function migotoDependency(mode: MigotoMode | undefined, importer: Importer, role: MigotoDependency['role']) {
  return migotoCapability(mode, importer)?.dependencies.find(item => item.role === role)
}

export function migotoDeployed(mode: MigotoMode | undefined, importer: Importer) {
  if (!mode) return false
  if (loaderFor(mode).protocol !== 'importer') return importer.dx12Deployments?.includes(mode) ?? false
  // 旧部署收据缺少模式字段，新收据需要和当前选择的模式匹配。
  return Boolean(importer.deployment) && (!importer.deploymentMode || importer.deploymentMode === mode)
}

// 版本由宿主的已校验快照提供。只读取声明指定的自有字段，不求值表达式。
export function loaderVersion(mode: MigotoMode, importer?: Importer) {
  const current = runtimeField(importer, loaderFor(mode).version)
  return typeof current === 'string' ? current : undefined
}

export function migotoImporterLabel(mode: MigotoMode, importer?: Importer) {
  const entry = loaderFor(mode)
  if (entry.protocol === 'importer' && importer?.name) return `${importer.name} · ${entry.label}`
  // 代理协议还不可用时，显示当前检测到的提供方，供用户检查部署状态。
  if (entry.protocol === 'proxy' && (!importer || !isMigotoModeAvailable(mode, importer))) {
    return migotoModeStatus(mode, importer)?.label ?? entry.workspace.toUpperCase()
  }
  return entry.label
}

export function migotoModeStatus(mode: MigotoMode, importer?: Importer) {
  const protocol = loaderFor(mode).protocol
  for (const metadata of Object.values(loaderPolicy.statuses)) {
    if (!metadata.shownFor?.includes(protocol)) continue
    const value = runtimeField(importer, metadata.field)
    const provider = runtimeField(value, 'importer')
    if (typeof provider === 'string') {
      const version = runtimeField(value, 'version')
      return { ...statusFor(provider), version: typeof version === 'string' ? version : undefined }
    }
    // 早期快照可仅记录就绪状态，此字段只用于展示。
    if (metadata.legacy && value) return { ...metadata, version: undefined }
  }
}

export function isMigotoModeAvailable(mode: MigotoMode, importer: MigotoSnapshot['importers'][number]) {
  return Boolean(migotoCapability(mode, importer))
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
