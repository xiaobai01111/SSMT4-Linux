import { expect, vi } from 'vitest'
import { nextTick } from 'vue'
import App from '../../../src/App.vue'
import type { DownloadJob, RemoteModTarget } from '../../../src/desktop/bridge'
import type { RemoteModBridge, RemoteModDetails, RemoteModItem, RemoteModSite, RemoteModSites } from '../../../src/features/mods/model'
import { downloadsHost, job } from '../operations/downloads'
import { mountSurface } from '../support/mount'
import { button, element, t, workspaceHost } from './workspace'

type Downloads = NonNullable<Window['ssmt4Desktop']>['downloads']

// 原站、账号与附件授权使用不同链接，便于定位路由选择错误。
export const remoteItem: RemoteModItem = {
  id: 47, name: 'Lantern FX', author: 'Blue Frame', category: 'Shaders', url: 'https://example.test/mods/47',
}
export const indexUrl = 'https://example.test/catalog'
export const accountUrl = 'https://example.test/account'
export const grantUrl = 'https://example.test/files/7'
export function accountSite(configured = false): RemoteModSite {
  // 测试来源的标识、显示名和许可方案互不相同，避免 UI 把任何一项写成站点白名单。
  return { id: 'nexus', name: 'Fixture Mods', account: { configured, url: accountUrl }, grantScheme: 'fixture-permit' }
}

export const sites: RemoteModSites = {
  available: true,
  // 首项是默认来源，Nexus 未配置密钥时仍支持搜索。
  providers: [{ id: 'gamebanana', name: 'GameBanana', account: null, grantScheme: null }, accountSite()],
  websites: { 'Mod Archive': indexUrl },
}
export const fileDetails: RemoteModDetails = {
  name: 'Lantern FX archives',
  // 反转编号顺序，确认下载用的是选中的附件 ID 而不是索引或第一项。
  files: [{ id: 13, name: 'Performance.7z', size: 4096 }, { id: 7, name: 'Full.zip', size: 8192, url: grantUrl }],
}

// 不透明版本字符串与结构化字段分开，避免测试依赖生产环境的内部编码。
export function remoteJob(jobId: string, name: string, remoteMod: RemoteModTarget): DownloadJob {
  return { ...job(jobId, name, 'queued'), kind: 'remoteMod', actions: ['cancel'], remoteMod }
}

export function remoteHost() {
  const workspace = workspaceHost()
  const active: DownloadJob[] = []
  const { bridge, history } = downloadsHost(active)
  // 入队回执与后续轮询共享活动列表；终态由各个用例控制。
  const enqueueRemoteMod = vi.fn<Downloads['enqueueRemoteMod']>().mockImplementation(async (game, task, workspace, provider, item, file, name) => {
    const queued = remoteJob('47', name, { game, task, workspace, provider, item, file })
    active.push(queued)
    return { value: queued }
  })
  // 浏览交给来源桥，提交交给下载桥，避免客户端走错通道时测试误通过。
  const remoteMods = {
    sources: vi.fn<RemoteModBridge['sources']>().mockResolvedValue(sites),
    catalog: vi.fn<RemoteModBridge['catalog']>().mockResolvedValue({ items: [remoteItem], more: true }),
    description: vi.fn<RemoteModBridge['description']>().mockResolvedValue({ description: '', images: [] }),
    details: vi.fn<RemoteModBridge['details']>().mockResolvedValue(fileDetails),
    credential: vi.fn<RemoteModBridge['credential']>().mockImplementation(async (_game, _provider, token) => token !== null),
  }
  return { ...workspace, databaseReady: true, remoteMods, active, history, downloads: { ...workspace.downloads, ...bridge, enqueueRemoteMod } }
}

// 挂载根组件才能启动窗级下载轮询，并让它独立于 Mod 路由存活。
export function mountRemoteJobs(host: object) {
  return mountSurface(App, { path: '/mods?tab=remote', globals: { ssmt4Desktop: host } })
}

export async function remoteReady(root: HTMLElement) {
  const panel = element(root, '.remote-mods')
  // 先移除上一页的节点；同名条目不能成为新目录已就绪的证据。
  await nextTick()
  await vi.waitFor(() => expect(panel.querySelector('.remote-row .mod-name')?.textContent).toBe(remoteItem.name))
  return panel
}

export async function openFiles(panel: HTMLElement) {
  // 选择目录条目只是读取附件，真实对话框打开后才能提交。
  const dialog = element<HTMLDialogElement>(panel, 'dialog')
  const choose = button(panel, 'mods.remote.chooseFile')
  // 首次目录可能先于导入器快照到达，按钮要等安装任务号才能点击。
  await vi.waitFor(() => expect(choose.disabled).toBe(false))
  choose.click()
  await vi.waitFor(() => expect(dialog.open).toBe(true))
  expect(dialog.textContent).toContain(t('mods.remote.ruleKeepDisabled'))
  return dialog
}
