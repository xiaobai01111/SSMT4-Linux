import { expect, vi } from 'vitest'
import { nextTick } from 'vue'
import { translate } from '../../../src/shared/translate.ts'
import type { GameInstallStatus, GameResource } from '../../../src/desktop/bridge'
import type { MigotoBridge, MigotoSnapshot } from '../../../src/features/mods/migoto'
import type { LocalModEntry } from '../../../src/features/mods/model'
import ModsView from '../../../src/views/ModsView.vue'
import { mountSurface } from '../support/mount'

export const game: GameResource = {
  id: 'arcade', name: 'Arcade', revision: '1', iconPath: 'icon.png', backgroundPath: 'cover.png', hasBackground: true,
}
export const otherGame: GameResource = {
  id: 'harbor', name: 'Harbor', revision: '1', iconPath: '', backgroundPath: '', hasBackground: false,
}
// 任务号不能经过数字转换，否则打开目录或下载时会指向错误的安装记录。
export const taskId = '9223372036854775806'
export const gameDirectory = '/data/Game/' + taskId
export const diagnosticId = 'cafe-1-2'
// 名称顺序与启停顺序故意不一致，以区分偏好中的两种排序规则。
export const zebra: LocalModEntry = {
  id: 'zebra', name: 'Zebra Lighting', relativePath: 'Mod/DX11/Mods/Zebra', enabled: true,
  category: 'shader', author: 'Blue Frame', size: 2048, version: '2.4', updatedAt: '2025-05-06',
}
export const atlas: LocalModEntry = { id: 'atlas', name: 'Atlas HUD', relativePath: 'Mod/DX11/Mods/.Mods/Atlas.disable', enabled: false }
// 散装 INI 能显示但不能移动，防止批量选择顺带处理不受管理的文件。
export const loose: LocalModEntry = {
  id: 'loose', name: 'Spark.ini', relativePath: 'Mod/DX11/Mods/Spark.ini', enabled: true, actionable: false,
}
export const localMods = [zebra, atlas, loose]

export const importer: MigotoSnapshot['importers'][number] = {
  capabilities: [{ mode: 'dx11', workspace: 'dx11', dependencies: [{ role: 'library', source: 'xxmi-libs' }, { role: 'importer', source: 'arcade-xxmi' }] }],
  id: 'arcade-xxmi', gameId: game.id, name: 'Arcade XXMI', repo: 'example/XXMI', taskId,
  options: {
    executable: '', packageDirectory: '', libraryDirectory: '', arguments: '', method: 'direct', priority: 'normal',
    delay: 0, timeout: 30, injection: 'hook', forceRendering: false, silentWarnings: false,
    hunting: false, exportShaders: false, callLogging: false, debugLogging: false,
  },
  deployment: { library: '1.0', importer: '1.0' },
}
// 在宿主返回带尾斜杠的目录时，受管路径不应出现双斜杠。
export const snapshot: MigotoSnapshot = { enabled: true, dataDir: '/data/', importers: [importer] }

type Desktop = NonNullable<Window['ssmt4Desktop']>

export function workspaceHost() {
  // 每个用例独立创建宿主方法，只覆写需要观察或延迟的回执。
  const list = vi.fn<Desktop['gameResources']['list']>().mockResolvedValue([{ ...game }, { ...otherGame }])
  // 图像缓存按资源对象区分；不同宿主会话不能复用前一个用例的图像。
  const homeGames = vi.fn<Desktop['homeGames']>().mockResolvedValue({ ids: [game.id], selected: game.id })
  const artwork = vi.fn<Desktop['gameResources']['artwork']>().mockResolvedValue(null)
  const read = vi.fn<MigotoBridge['read']>().mockResolvedValue(snapshot)
  const mods = vi.fn<MigotoBridge['mods']>().mockResolvedValue(localMods)
  const openModFolder = vi.fn<MigotoBridge['openModFolder']>().mockResolvedValue({ path: gameDirectory + '/Mod/DX11/Mods' })
  // 仅主游戏已在设置中分配加载器，关闭加载仍允许管理已分配的库。
  const profile = vi.fn<Desktop['gameProfiles']['read']>().mockImplementation(async id => ({
    value: id === game.id ? { launch: { migotoMode: 'dx11', migotoEnabled: false } } : null,
  }))
  const patch = vi.fn<Desktop['gameProfiles']['patch']>().mockImplementation(async (_game, json) => {
    const { expected, launch } = JSON.parse(json)
    return { value: { profile: { ...expected, launch: { ...expected.launch, ...launch } }, conflict: false } }
  })
  const loaderCheck = vi.fn<Desktop['gameProfiles']['loaderCheck']>().mockResolvedValue({ value: { ready: true, checks: [] } })
  const status = vi.fn<Desktop['downloads']['gameStatus']>().mockImplementation(async (gameId) => {
    // 只有主游戏已安装；另一款仍可在同一工作区浏览，但没有在线 Proton 安装。
    const value: GameInstallStatus = {
      gameId, options: null, job: null, maintenance: null, pendingLocation: null, containerLogs: null, error: null,
      imported: null, importChannels: [], externalUpdate: null,
      installed: gameId === game.id ? {
        gameDir: '/games/arcade', prefix: '/prefix/arcade', jobId: taskId,
        online: true, channel: 'local', quality: 'standard', version: '1.0',
      } : null,
    }
    return { value }
  })
  const openWebLink = vi.fn<Desktop['openWebLink']>().mockResolvedValue(true)
  return {
    gameResources: { list, artwork }, homeGames, modManagement: { read, mods, openModFolder },
    gameProfiles: { read: profile, patch, loaderCheck }, downloads: { gameStatus: status }, openWebLink,
  }
}

export function mountMods(desktop?: object, path = '/mods') {
  // 不提供桌面宿主时走实际浏览器路径，而非替换工作区组合式函数。
  return mountSurface(ModsView, { path, globals: { ssmt4Desktop: desktop } })
}

export const t = (key: string, params?: Record<string, string | number>) => translate('zh-CN', key, params)

export function element<T extends Element = HTMLElement>(scope: ParentNode, selector: string) {
  const found = scope.querySelector<T>(selector)
  if (!found) throw new Error(`未找到控件：${selector}`)
  return found
}

export function notifications(text: string, scope: ParentNode = document) {
  return [...scope.querySelectorAll('.el-notification.app-feedback')].filter(node => node.textContent?.includes(text))
}

export function button(scope: ParentNode, key: string) {
  const found = [...scope.querySelectorAll('button')].find(candidate => candidate.textContent?.trim() === t(key)
    || candidate.getAttribute('aria-label') === t(key))
  if (!found) throw new Error(`未找到按钮：${t(key)}`)
  return found
}

// 按可访问名称找分区和游戏，不依赖游戏排序。
export function sectionTab(root: HTMLElement, section: string) {
  return button(element(root, '.mod-tabs'), 'mods.nav.' + section)
}

export function chooseGame(root: HTMLElement, gameId: string) {
  element<HTMLButtonElement>(root, `.game-picker button[value="${gameId}"]`).click()
  return nextTick()
}

export function select(control: HTMLSelectElement, value: string) {
  // 原生选择框直接设值不会发送 change。
  control.value = value
  control.dispatchEvent(new Event('change', { bubbles: true }))
  return nextTick()
}

export function enter(control: HTMLInputElement, value: string) {
  // 触发原生输入事件才能走组件的 v-model 和搜索状态。
  control.value = value
  control.dispatchEvent(new Event('input', { bubbles: true }))
  return nextTick()
}

export function localRow(panel: HTMLElement, name: string) {
  // 通过条目复选框的可访问名称定位，不依赖排序后的行号。
  return element<HTMLInputElement>(panel, `.mod-row input[aria-label="${name}"]`).closest('li')!
}

export function localRows(root: ParentNode) {
  return [...root.querySelectorAll('.mod-row .mod-name')].map(name => name.textContent?.trim())
}

export async function localReady(root: HTMLElement) {
  const panel = element(root, '.local-mods')
  // 事件刚发出时，等禁用状态更新后再观察是否已结束 IPC。
  await nextTick()
  await vi.waitFor(() => expect(button(panel, 'mods.local.importMod').disabled).toBe(false))
  return panel
}
