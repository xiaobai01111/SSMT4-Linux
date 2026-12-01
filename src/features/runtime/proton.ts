import type { UiTranslator } from '@/composables/useUiText'
import type { LocalProton, ProtonFamily } from '@/desktop/bridge'

export interface ProtonGroup {
  id: string
  name: string
  remote?: ProtonFamily
  local: LocalProton[]
}

function sourceId(item: LocalProton, families: ProtonFamily[]) {
  // Steam 和手动安装没有收据，目录名即使与远程附件同名也不能认作受管版本。
  if (!item.managed) return ''
  // 登记的来源优先于附件命名和当前清单；改名或离线都不会改变安装身份。
  if (item.familyId) return item.familyId
  // 安装标识由来源、发布和附件 ID 组成。来源改名或版本滚出目录后仍可归组。
  const source = /^([\w-]+)\.\d+\.\d+$/.exec(item.id)?.[1]
  if (source) return source
  // 自定义来源脚本可以沿用自己的版本标识，优先核对完整 ID，再读取收据中的名称。
  const catalog = families.find(family => family.versions.some(version => version.id === item.id))
  return catalog?.id ?? families.find(family => family.name === item.family)?.id ?? ''
}

export function groupProtonVersions(families: ProtonFamily[], versions: LocalProton[]) {
  const groups = new Map<string, ProtonGroup>()
  for (const remote of families) {
    groups.set(remote.id, { id: remote.id, name: remote.name, remote, local: [] })
  }
  for (const version of versions) {
    const id = sourceId(version, families)
    // 远程查询失败或来源已移除时，本地收据仍能提供发行版名称和卸载入口。
    const group: ProtonGroup = groups.get(id) ?? { id, name: id && (version.family || id), local: [] }
    group.local.push(version)
    groups.set(id, group)
  }
  return [...groups.values()]
}

// 以下只判断资源是否允许操作；请求在途、库锁与查询错误由页面单独处理。
export function canInstallRelease(family: ProtonFamily | undefined, id: string | undefined, installed: ReadonlySet<string>) {
  return Boolean(family?.installable && !family.error && id && !installed.has(id))
}

export function canRemoveLocal(item: LocalProton | undefined) {
  // 缺入口或旧包是源码不影响所有权；missing 表示原生端不能核实目录和收据。
  return Boolean(item?.managed && !item.missing)
}

export function localOptions(versions: LocalProton[], t: UiTranslator) {
  const repeated = new Map<string, boolean>()
  for (const { version } of versions) repeated.set(version, repeated.has(version))
  return versions.map(item => {
    const parts = [item.version, item.imported ? t('proton.family.imported') : item.source]
    // 同标签时显示完整附件标识；外部同名工具没有附件标识，按真实目录区分。
    if (repeated.get(item.version) === true) {
      if (item.arch) parts.push(item.arch)
      parts.push(item.managed ? item.id : item.path)
    }
    if (item.packageType === 'source') parts.push(t('proton.local.legacySource'))
    if (item.missing) parts.push(t(item.managed ? 'proton.local.ownershipUnknown' : 'proton.local.missingDirectory'))
    return { path: item.path, label: parts.join(' · ') }
  })
}

export function protonReleaseDate(published: string) {
  // 用 UTC 日历日展示上游发布时间，跨时区查看同一附件时日期一致。
  const timestamp = Date.parse(published)
  return Number.isFinite(timestamp) ? new Date(timestamp).toISOString().slice(0, 10) : ''
}
