import { expect, vi } from 'vitest'
import { nextTick } from 'vue'
import { translate } from '../../../src/shared/translate.ts'

export const t = (key: string, params?: Record<string, string | number>) => translate('zh-CN', key, params)

// 通知可能附带诊断号；以可见文案定位卡片，不依赖堆叠顺序。
export function notice(text: string) {
  return vi.waitFor(() => {
    const alert = [...document.querySelectorAll('.el-notification.app-feedback')].find(el => el.textContent?.includes(text))
    expect(alert, text).toBeDefined()
    return alert!
  })
}

export function button(scope: ParentNode, key: string) {
  const label = t(key)
  const match = [...scope.querySelectorAll('button')].find(el => el.textContent?.trim() === label)
  expect(match, label).toBeDefined()
  return match!
}

// 更改必须经过浏览器事件，避免测试直接写入 Pinia 草稿。
export async function enter(control: HTMLInputElement | HTMLSelectElement, value: string) {
  control.value = value
  control.dispatchEvent(new Event(control instanceof HTMLSelectElement ? 'change' : 'input', { bubbles: true }))
  await nextTick()
}

// 固定宿主诊断号便于区分原始错误与面向用户的本地化提示。
export const operationId = 'aa-42-01'
export const failure = (error: string) => ({ error, operationId })
