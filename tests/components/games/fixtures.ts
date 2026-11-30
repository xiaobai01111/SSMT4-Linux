import { expect, vi } from 'vitest'
import { nextTick } from 'vue'
import { translate } from '../../../locales/translate.mjs'
import type { GameInstallStatus, GameResource } from '../../../src/desktop'

export const t = (key: string, params?: Record<string, string | number>) => translate('zh-CN', key, params)

// 本地化标签也是实际控件契约；不要让用例依赖字段的排列顺序。
export function button(scope: ParentNode, key: string) {
  const label = t(key)
  const result = [...scope.querySelectorAll('button')].find(el =>
    el.getAttribute('aria-label') === label || el.textContent?.trim() === label)
  expect(result, label).toBeDefined()
  return result!
}

// 兼容显式 for 关联和包裹式标签；忽略 select 中的选项文本。
export function field<T extends HTMLInputElement | HTMLSelectElement>(scope: ParentNode, key: string) {
  const label = t(key)
  const wrapper = [...scope.querySelectorAll('label')].find(el =>
    [...el.childNodes].some(node => node.nodeType === Node.TEXT_NODE && node.textContent?.trim() === label))
  const control = wrapper?.control
  expect(control, label).toBeTruthy()
  return control as T
}

// 文本框与下拉框的原生事件不同，直接赋值不会驱动 Vue 的草稿模型。
export async function enter(el: HTMLInputElement | HTMLSelectElement, value: string) {
  el.value = value
  el.dispatchEvent(new Event(el instanceof HTMLSelectElement ? 'change' : 'input', { bubbles: true }))
  await nextTick()
}

export function notice(text: string) {
  // 文案可能带诊断号，定位正文而不是绑定通知容器的样式。
  return vi.waitFor(() => {
    const alert = [...document.querySelectorAll('[role="alert"]')].find(el => el.textContent?.includes(text))
    expect(alert, text).toBeDefined()
    return alert!
  })
}

// 缺少登记媒体是正常资源状态，不以假图片替代这条回退路径。
export function resource(id = 'atlas', name = 'Atlas'): GameResource {
  return { id, name, revision: 'r1', iconPath: '', backgroundPath: '', hasBackground: false }
}

// 使用超过 JS 安全整数上限的任务编号，测试路径不应将宿主身份转换成 number。
export const installed = {
  jobId: '9223372036854775806', gameDir: '/games/atlas', prefix: '/prefixes/atlas',
  online: true, channel: 'global', quality: 'high', version: '2.1.0',
} satisfies NonNullable<GameInstallStatus['installed']>

// 默认是成功读取但尚未安装的状态，不等同于没有取得任何回执。
export function installStatus(patch: Partial<GameInstallStatus> = {}): GameInstallStatus {
  return { gameId: 'atlas', options: null, installed: null, job: null, pendingLocation: null,
    maintenance: null, containerLogs: null, error: null, ...patch }
}
