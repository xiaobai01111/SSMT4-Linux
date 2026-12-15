import { migotoDeployed } from '../games/migoto'
import { loaderFor, type MigotoMode } from '../games/launch'
import type { MigotoSnapshot } from './migoto'

type Importer = MigotoSnapshot['importers'][number]

// 设置和管理页都只展示与当前原生协议绑定的宿主库，不向文件操作接口传递路径。
export function nativeLibraryFolder(mode: MigotoMode, importer: Importer) {
  const loader = loaderFor(mode)
  if (loader.library !== 'native' || !Object.hasOwn(importer, loader.pinField)) return
  const pin: unknown = importer[loader.pinField as keyof Importer]
  if (!pin || typeof pin !== 'object' || !('library' in pin) || typeof pin.library !== 'string' || !pin.library) return
  return `${loader.libraryRoot}/${pin.library}`
}

// 总览与设置使用同一条部署收据，优先指出需要重新部署的版本。
export function deploymentStatus(mode: MigotoMode, importer?: Importer) {
  if (importer?.staleDeployments?.includes(mode)) return 'migoto.panel.stale'
  return importer && migotoDeployed(mode, importer) ? 'mods.sidebar.deployed' : 'mods.sidebar.notDeployed'
}
