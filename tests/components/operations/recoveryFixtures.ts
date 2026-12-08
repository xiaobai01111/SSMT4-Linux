import { vi } from 'vitest'
import DataRecoverySettings from '@/components/settings/maintenance/DataRecoverySettings.vue'
import type { MetadataStatus } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'

type Bridge = NonNullable<Window['ssmt4Desktop']>['metadata']

// 默认回执可立即完成；有在途时序的用例逐笔换成可控的 Promise。
export function recoveryHost(value: MetadataStatus) {
  const pending = { ...value, pending: true }
  return {
    status: vi.fn<Bridge['status']>().mockResolvedValue({ value }),
    check: vi.fn<Bridge['check']>().mockResolvedValue({ value }),
    cancelCheck: vi.fn<Bridge['cancelCheck']>().mockResolvedValue({ value: { requested: true } }),
    plan: vi.fn<Bridge['plan']>().mockResolvedValue({ value: pending }),
    cancel: vi.fn<Bridge['cancel']>().mockResolvedValue({ value }),
    restart: vi.fn<Bridge['restart']>().mockResolvedValue({ value: pending }),
    history: vi.fn<Bridge['history']>().mockResolvedValue({ value: { rows: [], nextCursor: null } }),
  }
}

export function mountRecovery(metadata: Partial<Bridge>) {
  return mountSurface(DataRecoverySettings, { globals: { ssmt4Desktop: { metadata } } })
}

// 以当前页面为范围，避免误点另一个窗口、通知或表单的同名操作。
export function control(root: ParentNode, action: string) {
  return root.querySelector<HTMLButtonElement>(`#metadata-${action}`)!
}

export function row(root: ParentNode, kind: string, { source = 'trusted', key }: { source?: string, key?: string } = {}) {
  // 同类项目可以来自不同游戏；同游戏也可同时展示 .bak 和可信副本。
  return root.querySelector<HTMLTableRowElement>(`[data-kind="${kind}"][data-source="${source}"]${key ? `[data-key="${key}"]` : ''}`)!
}

export function option(root: ParentNode, action: string) {
  return root.querySelector<HTMLInputElement>(`input[value="${action}"]`)!
}
