import { expect, vi } from 'vitest'
import type { MetadataStatus } from '@/desktop/bridge'
import SettingsView from '@/views/SettingsView.vue'
import { mountSurface } from '../support/mount'
import { control } from './recoveryFixtures'

type Bridge = NonNullable<Window['ssmt4Desktop']>['metadata']

// 离线项目不参与确认；关联要求在预览中可见，运行环境版本并未核验。
export const preview = {
  blocker: null,
  schemaOnly: false,
  items: [
    { id: 'launch', kind: 'game_launch_profiles', key: 'demo', game: 'demo', status: 'trusted', needsConfiguration: ['arguments'], runtimeRefs: ['Proton: GE-Proton10-3'] },
    { id: 'install', kind: 'installed-game', key: 'demo/job', game: 'demo', status: 'trusted', needsConfiguration: [] },
    { id: 'directory', kind: 'game_directory_imports', key: 'demo', game: 'demo', status: 'original', needsConfiguration: [], requires: 'install' },
    { kind: 'database', key: 'schema', status: 'trusted', needsConfiguration: [] },
    { kind: 'database', key: '*', status: 'unavailable', needsConfiguration: [], reason: '其余记录无法核验' },
    { kind: 'installed-game', key: 'other/job', game: 'other', status: 'unavailable', needsConfiguration: [], reason: '安装卷不在线' },
  ],
} satisfies NonNullable<MetadataStatus['rebuild']>

// 共用校验标识让重建测试能够对照实际提交的项目和过期回执。
export const initial: MetadataStatus = {
  reportId: 'a'.repeat(64), directory: '/test/Metadata', startedAt: null, closedAt: null,
  interrupted: false, mode: 'recovery', pending: false, items: [], rebuild: preview, rebuiltAt: null,
}

// 预览与待办共享报告，不得仅凭待办或重启请求显示发布成功。
export function host(value = initial) {
  // 重建和档案待办的 scope 独立；浏览器流程不得误走数据库发布。
  const database = { ...value, pending: true, planProgress: { scope: 'database', phase: 'queued', items: [] } } satisfies MetadataStatus
  const browser = { ...value, pending: true, planProgress: { scope: 'browser', phase: 'queued', items: [] } } satisfies MetadataStatus
  return {
    // 页面首次挂载只读宿主最近的回执；重新校验是独立的用户操作。
    status: vi.fn<Bridge['status']>().mockResolvedValue({ value }),
    check: vi.fn<Bridge['check']>().mockResolvedValue({ value }),
    plan: vi.fn<Bridge['plan']>(),
    rebuild: vi.fn<Bridge['rebuild']>().mockResolvedValue({ value: database }),
    rebuildBrowserProfile: vi.fn<Bridge['rebuildBrowserProfile']>().mockResolvedValue({ value: browser }),
    cancel: vi.fn<Bridge['cancel']>().mockResolvedValue({ value }),
    restart: vi.fn<Bridge['restart']>().mockResolvedValue({ value: database }),
    previewDiagnosticReport: vi.fn<Bridge['previewDiagnosticReport']>(),
    saveDiagnosticReport: vi.fn<Bridge['saveDiagnosticReport']>(),
  }
}

// Chromium 隔离和普通窗口使用同一个设置入口。
export function mount(metadata: Omit<Bridge, 'history'>, recovery = true) {
  return mountSurface(SettingsView, {
    path: '/settings?section=data-recovery',
    globals: { ssmt4Desktop: { metadata, recovery } },
  })
}

export function checkbox(root: ParentNode, id: string) {
  return root.querySelector<HTMLInputElement>(`input[type="checkbox"][value="${id}"]`)!
}

// 等真实对话框打开再按确认，隐藏在 DOM 里的控件不代表用户已批准。
export async function confirmDialog(root: ParentNode, action: 'rebuild' | 'profile-rebuild' | 'restart') {
  control(root, action).click()
  const selector = '#metadata-confirmation[open]'
  await vi.waitFor(() => expect(root.querySelector(selector)).not.toBeNull())
  return root.querySelector<HTMLDialogElement>(selector)!
}
