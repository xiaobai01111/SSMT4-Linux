import { runtimeConfig } from '../../shared/toml.ts'
import { webAddress } from '../../shared/webAddress.ts'

const catalogIcons = ['home', 'download', 'folder', 'monitor', 'layers', 'grid', 'link'] as const
type CatalogIcon = typeof catalogIcons[number]
type Entry = { url: string, icon: CatalogIcon, detail: string, name?: string, name_key?: string }
type Group = { title: string, sites: Entry[] }

const text = (value: unknown) => typeof value === 'string' && value.trim().length > 0
const icon = (value: unknown): value is CatalogIcon => catalogIcons.some(name => name === value)

function readSite(site: Entry): Entry {
  // 目录地址和用户书签共用浏览器导航的安全规则。
  const address = webAddress(site?.url)
  if (!address || !icon(site.icon) || !text(site.detail)) throw new Error('网站目录的地址、图标或说明无效')
  // 板块名称既可为站点原名，也可引用本地化资源。
  if (text(site.name) === text(site.name_key)) throw new Error('网站目录必须登记名称或翻译键')
  return { ...site, url: address }
}

// 保留发布者指定的分组和链接顺序。
function readGroup(group: Group): Group {
  if (!text(group?.title) || !Array.isArray(group.sites) || !group.sites.length) throw new Error('网站目录的分组声明无效')
  return { title: group.title, sites: group.sites.map(readSite) }
}

// 模块来自同一运行快照，允许发行人员调整站点目录。
export function websiteCatalog() {
  return parseWebsiteCatalog(runtimeConfig('websiteCatalog'))
}

export function parseWebsiteCatalog(config: { groups: Group[] }) {
  if (!Array.isArray(config.groups) || !config.groups.length) throw new Error('网站目录缺少分组')
  return config.groups.map(readGroup)
}
