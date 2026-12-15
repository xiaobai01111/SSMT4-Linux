import { expect, vi } from 'vitest'
import type { MetadataItem, MetadataStatus } from '@/desktop/bridge'
import { control, mountRecovery, recoveryHost } from './recoveryFixtures'

// 回执使用宿主可公开的字段；页面不应接触可信内容或任意目标路径。
// 使用按游戏保存的配置差异；全局主题和语言不属于这份报告。
export const gameConfig: MetadataItem = {
  id: 'game-trusted', kind: 'config-game', key: 'demo', state: 'changed', fields: ['display_mode', 'resolution'],
  generation: 3, source: 'trusted', actions: ['restore', 'accept'], needsConfiguration: ['environment secret'],
}
// 新增的数据库记录只提供接受方向；没有记录可作为还原来源。
export const profile: MetadataItem = {
  id: 'profile-current', kind: 'game_launch_profiles', key: 'demo', state: 'added', fields: [], generation: 0, actions: ['accept'],
}
// 缺失依然可以经用户明确确认接受，不能与单纯的当前值变更混用文案。
export const missing: MetadataItem = {
  id: 'missing', kind: 'config-game', key: 'another-game', state: 'missing', fields: [], generation: 2, actions: ['restore', 'accept'],
}
// 保留宿主的原始原因，区别于有本地化键的标准存储位置错误。
export const blocked: MetadataItem = {
  id: 'blocked', kind: 'installed-game', key: 'demo-install', state: 'unavailable', fields: [], generation: 1,
  actions: [], reason: '安装本体标识已改变；未重新登记',
}
export const unobservedBrowser: MetadataItem = {
  id: 'browser-unobserved', unobservedBrowser: true, kind: 'browser', key: 'a'.repeat(64), state: 'runtime-pending',
  generation: 0, fields: [], actions: [], reason: '无法在已登记的 Chromium 档案与来源中核对数据', source: 'trusted',
}
// 就算回执列出 restore，在途中也不能让用户提交一项无法离线协调的操作。
const runtime: MetadataItem = {
  id: 'runtime', kind: 'installed-component', key: 'proton/demo', state: 'runtime-pending', fields: [], generation: 1, actions: ['restore'],
}
const database: MetadataItem = {
  id: 'schema', kind: 'database', key: 'schema', state: 'missing', fields: [], generation: 1, actions: ['restore'],
  reason: '业务库文件缺失，不能接受删除',
}
export const report: MetadataStatus = {
  reportId: 'initial-check', directory: '/home/example/.SSMT4-Linux/Metadata', startedAt: 1712345000, closedAt: 1712344000,
  interrupted: true, mode: 'recovery', pending: false, items: [gameConfig, profile, missing, blocked, runtime, database],
}
// 待办记录的是对象身份与核验状态，不再携带审阅时的恢复方向。
export const planItems = [gameConfig, profile, missing].map(({ kind, key }) => ({ kind, key, verified: false }))
export const queued: MetadataStatus = { ...report, pending: true, planProgress: { scope: 'items', phase: 'queued', items: planItems } }

export const host = (value = report) => recoveryHost(value)
export const mount = (metadata = host()) => mountRecovery(metadata)

// 等待真实 dialog 启动，不能拿 DOM 中预先渲染的隐藏节点当作已确认。
export async function confirmation(root: ParentNode, action: 'plan' | 'full-backup' | 'restart') {
  control(root, action).click()
  return vi.waitFor(() => {
    const dialog = root.querySelector<HTMLDialogElement>('#metadata-confirmation[open]')
    expect(dialog).not.toBeNull()
    return dialog!
  })
}
