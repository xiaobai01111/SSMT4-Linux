import { expect, vi } from 'vitest'
import { nextTick } from 'vue'
import type { MigotoBridge, MigotoOptions, MigotoSnapshot, MigotoVersion } from '@/features/mods/migoto'
import { uiText } from '@/shared/ui-text'

export const core = 'xxmi-libs'
// 模拟宿主的十进制任务标识，以暴露任何转换为 JS number 时的截断。
export const taskId = '9007199254740993'
export const options: MigotoOptions = {
  executable: '/fixtures/ssmt4-bridge.exe', packageDirectory: '', libraryDirectory: '', arguments: '',
  method: 'direct', priority: 'normal', delay: 0, timeout: 2, injection: 'hook',
  forceRendering: false, silentWarnings: false, hunting: false, exportShaders: false, callLogging: false, debugLogging: false,
}

// 第二个导入器已登记来源但尚未安装游戏，避免把资源包可用性和部署资格混为一谈。
export const gimi = {
  id: 'gimi', name: 'GIMI', repo: 'SilentNightSound/GIMI-Package', gameId: 'genshin-impact', gameName: '原神',
  options, taskId,
}
export const srmi = {
  id: 'srmi', name: 'SRMI', repo: 'SpectrumQT/SRMI-Package', gameId: 'honkai-star-rail', options,
}
export const snapshot: MigotoSnapshot = { enabled: false, dataDir: '/launcher/data/', importers: [gimi, srmi] }

// 使用可复现的宿主诊断号，检查私有错误原文没有泄露到界面。
export const failure = { error: 'private host path /srv/migoto/registry', operationId: 'a-1-2' }
export const t = (key: string, params?: Record<string, string | number>) => uiText('zh-CN', key, params)

// 以跨午夜的上游时间测试 UTC 日期，避免用本机时区得到另一日。
export function version(version: string, traits: Partial<Omit<MigotoVersion, 'version'>> = {}): MigotoVersion {
  return { version, size: 2048, publishedAt: '2026-02-01T23:30:00-02:00', ...traits }
}

// 写操作没有通用成功回执；用例必须声明宿主实际保存或拒绝的状态。
export function desktopMigoto(initial = snapshot) {
  return {
    read: vi.fn<MigotoBridge['read']>().mockResolvedValue(initial),
    local: vi.fn<MigotoBridge['local']>().mockResolvedValue([]),
    releases: vi.fn<MigotoBridge['releases']>().mockResolvedValue([]),
    save: vi.fn<MigotoBridge['save']>(), deploy: vi.fn<MigotoBridge['deploy']>(), undeploy: vi.fn<MigotoBridge['undeploy']>(),
    mods: vi.fn<MigotoBridge['mods']>().mockResolvedValue([]),
  }
}

export function at<T extends Element>(root: ParentNode, selector: string) {
  const el = root.querySelector<T>(selector)
  if (!el) throw new Error(`Missing element: ${selector}`)
  return el
}

// 由 aria-labelledby 关联本地和远程面板，不依赖两张表的排列位置。
export function panel(root: ParentNode, kind: 'local' | 'releases') {
  return at(root, `.package-panel[aria-labelledby$="-${kind}"]`)
}

// 本地和远程表可同时有相同版本，先限定表格，再通过行标题匹配。
export function row(tablePanel: ParentNode, version: string) {
  const entry = [...tablePanel.querySelectorAll('tbody tr')].find(el => el.querySelector('th[scope="row"]')?.textContent === version)
  if (!entry) throw new Error(`Missing package version: ${version}`)
  return entry
}

// 按可见译文定位控件，也支持只有 aria-label 的增减按钮。
function named<K extends 'button' | 'label'>(root: ParentNode, tag: K, name: string) {
  const element = [...root.querySelectorAll(tag)].find(el => (el.getAttribute('aria-label') ?? el.textContent?.trim()) === name)
  if (!element) throw new Error(`Missing ${tag}: ${name}`)
  return element
}

export function action(root: ParentNode, key: string) {
  return named(root, 'button', t(key))
}

// 使用标签实际关联的控件，避免依赖挂载时生成的元素 ID。
export function field<T extends HTMLInputElement | HTMLSelectElement>(root: ParentNode, key: string, params?: Record<string, string>) {
  const name = t(key, params)
  const control = named(root, 'label', name).control
  if (!control) throw new Error(`Missing control for label: ${name}`)
  return control as T
}

export async function setValue(control: HTMLInputElement | HTMLSelectElement, value: string, event = 'input') {
  // 直接赋值不触发 v-model；事件与交互一致才能检验草稿或来源切换。
  control.value = value
  control.dispatchEvent(new Event(event, { bubbles: true }))
  await nextTick()
}

export function expectFailure(alert: Element, key: string) {
  expect(alert.textContent).toContain(`${t(key)} [诊断 ${failure.operationId}]`)
  expect(alert.textContent).not.toContain(failure.error)
}
