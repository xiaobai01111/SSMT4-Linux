import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import SettingsView from '@/views/SettingsView.vue'
import type { MetadataItem, MetadataStatus } from '@/desktop/bridge'
import { defaults } from '@/desktop/preferences'
import { usePreferencesStore } from '@/stores/preferences'
import { mountSurface } from '../support/mount'
import { button } from './dom'
import { control, mountRecovery, option, recoveryHost, row } from './recoveryFixtures'
import { confirmation, unobservedBrowser } from './recoveryReportFixtures'

// 构造包含一致项、差异项、缺失项与排除项的混合报告，验证健康概览与异常中心口径一致。
const consistentItem: MetadataItem = {
  id: 'ok-global', kind: 'config-global', key: 'global', state: 'consistent', fields: [], generation: 2, actions: [],
}
const changedItem: MetadataItem = {
  id: 'changed-game', kind: 'config-game', key: 'alpha', state: 'changed', fields: ['resolution'],
  generation: 3, source: 'trusted', actions: ['restore', 'accept'],
}
const missingItem: MetadataItem = {
  id: 'missing-game', kind: 'config-game', key: 'beta', state: 'missing', fields: [],
  generation: 2, source: 'trusted', actions: ['restore', 'accept'],
}
const excludedItem: MetadataItem = {
  id: 'cred-item', kind: 'credential', key: 'token', state: 'excluded', fields: [],
  generation: 0, actions: [], reason: 'dataRecovery.reason.credentialExcluded',
}

const mixedReport: MetadataStatus = {
  reportId: 'health-center-report', directory: '/home/example/.SSMT4-Linux/Metadata',
  startedAt: 1712346000, closedAt: 1712345000, interrupted: false, mode: 'recovery', pending: false,
  items: [consistentItem, changedItem, missingItem, excludedItem],
}

// 辅助定位健康概览与异常中心区域，确保断言精确命中对应功能块。
function overview(root: ParentNode) {
  return root.querySelector<HTMLElement>('.health-panel')!
}

function exceptions(root: ParentNode) {
  return root.querySelector<HTMLElement>('.exception-panel')!
}

test('健康概览区分运行模式与数据一致性，并在正常与空报告场景准确展示指标', async () => {
  // 正常模式但没有纳入校验的条目时，不能声称数据校验一致。
  const emptyNormal: MetadataStatus = {
    ...mixedReport, reportId: 'empty-normal', mode: 'normal', consistency: 'empty', startedAt: null, closedAt: 1712345000, items: [],
  }
  const { root: emptyRoot } = await mountRecovery(recoveryHost(emptyNormal))
  await vi.waitFor(() => expect(overview(emptyRoot)).not.toBeNull())
  expect(overview(emptyRoot).textContent).toContain('正常模式')
  expect(overview(emptyRoot).textContent).toContain('暂无可核验记录')
  expect(overview(emptyRoot).textContent).toContain('关闭校验')
  expect(exceptions(emptyRoot).textContent).toContain('未检测到需要手动处理的异常')
  // 没有重建需求时不渲染空的数据恢复占位卡片，保持页面精简。
  expect(emptyRoot.querySelector('.recovery-workspace')).toBeNull()

  // 临时档案且业务库不可用时，概览明确区分窗口运行受限与数据一致性状态。
  const degraded = recoveryHost({ ...emptyNormal, consistency: 'healthy', items: [consistentItem, excludedItem] })
  const { root } = await mountSurface(SettingsView, {
    path: '/settings?section=data-recovery',
    globals: { ssmt4Desktop: { metadata: degraded, recovery: true, databaseReady: false } },
  })
  await vi.waitFor(() => expect(overview(root)).not.toBeNull())
  expect(overview(root).textContent).toContain('校验一致')
  expect(overview(root).textContent).toContain('临时隔离档案')
  expect(overview(root).textContent).toContain('另有 1 项不纳入恢复')
  expect(root.querySelector<HTMLDetailsElement>('.tech-details')?.open).toBe(false)
})

test('未观测的浏览器来源不算异常或一致，手动复查后仍可处理真实记录', async () => {
  const otherSource: MetadataItem = { ...unobservedBrowser, id: 'browser-historical', key: 'b'.repeat(64) }
  const bookmarks: MetadataItem = {
    ...unobservedBrowser, unobservedBrowser: undefined, id: 'fresh-bookmarks', kind: 'browser-bookmarks', state: 'changed',
    generation: 2, actions: ['accept'], reason: null,
  }
  const unavailable: MetadataItem = { ...otherSource, unobservedBrowser: undefined, state: 'unavailable', reason: '已登记的浏览器档案身份已改变' }
  const damaged: MetadataItem = {
    ...otherSource, unobservedBrowser: undefined, id: 'damaged-bookmarks', kind: 'browser-bookmarks', key: 'e'.repeat(64), state: 'corrupted',
    generation: 2, reason: '书签内容已损坏，没有可用的可信副本',
  }
  // 已有待核对回执的条目不属于空观测，须保留原处理入口。
  const receipt: MetadataItem = {
    ...unobservedBrowser, unobservedBrowser: undefined, id: 'browser-receipt', key: 'c'.repeat(64),
    receiptGroup: 'd'.repeat(64), receiptState: 'unavailable',
  }
  const initial: MetadataStatus = { ...mixedReport, mode: 'normal', consistency: 'waiting', items: [unobservedBrowser, otherSource] }
  const fresh: MetadataStatus = { ...mixedReport, reportId: 'browser-recheck', items: [bookmarks, unavailable, damaged, receipt] }
  const metadata = recoveryHost(initial)
  metadata.check.mockResolvedValueOnce({ value: fresh })
  const { root, pinia } = await mountRecovery(metadata)
  await vi.waitFor(() => expect(overview(root)).not.toBeNull())
  // 没有可信基线的来源不能计入正常记录、异常或恢复目标。
  for (const label of ['待关注', '正常一致', '受保护项目']) {
    const metric = [...overview(root).querySelectorAll('.health-kpi')].find(kpi => kpi.querySelector('dt')?.textContent === label)
    expect(metric?.querySelector('strong')?.textContent?.trim()).toBe('0')
  }
  expect(root.querySelector('#recovery-overview-heading')?.textContent?.trim()).toBe('等待复查')
  expect(root.textContent).not.toContain('全部一致')
  expect(root.querySelector('.exception-panel .issue-item')).toBeNull()
  expect(root.querySelector('.protection-panel')).toBeNull()

  const notices = root.querySelectorAll('#metadata-browser-sources')
  expect(notices).toHaveLength(1)
  const notice = notices[0]!
  expect(notice.textContent).toContain('有 2 个浏览器来源尚未核对')
  expect(notice.textContent).toContain('不表示数据已丢失')
  const recheck = notice.querySelector('button')!
  expect(recheck.textContent).toMatch(/重新(?:校验|检查)/)
  // 来源摘要只进默认折叠的技术详情，折叠标题也不能泄露它。
  const details = root.querySelector<HTMLDetailsElement>('.advanced-panel details.tech-details')!
  expect(details.open).toBe(false)
  for (const { key } of initial.items) {
    expect(details.textContent).toContain(key)
    expect(details.querySelector('summary')?.textContent).not.toContain(key)
    expect(root.textContent?.replace(details.textContent!, '')).not.toContain(key)
  }

  // 切换语种仅重绘当前回执，只有用户点击才触发原生复查。
  vi.stubGlobal('ssmt4Preferences', { set: async () => ({ ...defaults, language: 'en' }) })
  await usePreferencesStore(pinia).update(['language', 'en'])
  expect(notice.textContent).toMatch(/sources/i)
  expect(recheck.textContent).toMatch(/check/i)
  expect(metadata.check).not.toHaveBeenCalled()
  expect(recheck.disabled).toBe(false)
  recheck.click()
  await vi.waitFor(() => expect(row(root, bookmarks.kind)).not.toBeNull())
  expect(metadata.check).toHaveBeenCalledOnce()
  expect(root.querySelector('#metadata-browser-sources')).toBeNull()

  // 同一个来源摘要现在对应真实书签；仅宿主列出的方向可保存。
  const bookmarksRow = row(root, bookmarks.kind, { key: bookmarks.key })
  expect(option(bookmarksRow, 'restore')).toBeNull()
  const accept = option(bookmarksRow, 'accept')
  expect(accept.checked).toBe(false)
  for (const item of [unavailable, damaged]) {
    const blocked = row(root, item.kind, { key: item.key })
    expect(blocked.textContent).toContain(item.reason)
    expect(blocked.querySelector('fieldset')).toBeNull()
    expect(exceptions(root).textContent).toContain(item.reason)
  }
  expect(row(root, receipt.kind, { key: receipt.key }).dataset.receiptState).toBe('unavailable')
  expect(root.querySelector('#metadata-receipt-unavailable')).not.toBeNull()

  accept.click()
  await nextTick()
  // 确认必须绑定复查返回的新报告，不能用旧报告授权处理新书签。
  control(await confirmation(root, 'plan'), 'confirm').click()
  expect(metadata.plan).toHaveBeenCalledExactlyOnceWith({
    reportId: fresh.reportId, items: [{ id: bookmarks.id, action: 'accept' }],
  })
})

test('异常中心按严重度排序，快捷选择与受保护项表格双向同步且支持定位明细', async () => {
  const metadata = recoveryHost(mixedReport)
  const { root } = await mountRecovery(metadata)
  await vi.waitFor(() => expect(exceptions(root).querySelectorAll('.issue-item')).toHaveLength(2))

  // 缺失项严重度高于变更项，应排在异常列表首位。
  const keys = [...exceptions(root).querySelectorAll('.issue-key')].map(node => node.textContent?.trim())
  expect(keys).toEqual(['beta', 'alpha'])

  // 通过异常中心快捷按钮选择后，受保护项目表内的单选状态同步更新。
  const firstCard = exceptions(root).querySelectorAll('.issue-item')[0]!
  button(firstCard, '从元数据还原').click()
  await nextTick()
  expect(option(row(root, 'config-game', { key: 'beta' }), 'restore').checked).toBe(true)
  expect(exceptions(root).textContent).toContain('已选 1 项')

  // 点击定位明细自动展开对应业务组并支持在异常处理栏清空选择。
  const configTrigger = root.querySelector<HTMLButtonElement>('[data-recovery-group="games"] > button')!
  configTrigger.click()
  await nextTick()
  expect(configTrigger.getAttribute('aria-expanded')).toBe('false')
  button(firstCard, '定位明细').click()
  await nextTick()
  expect(configTrigger.getAttribute('aria-expanded')).toBe('true')

  button(exceptions(root), '清空').click()
  await nextTick()
  expect(option(row(root, 'config-game', { key: 'beta' }), 'skip').checked).toBe(true)
})

test('受保护项目支持状态筛选，且备份与归档边界标识清晰', async () => {
  const { root } = await mountRecovery(recoveryHost(mixedReport))
  await vi.waitFor(() => expect(root.querySelector('.filter-bar')).not.toBeNull())

  // 切换到“一致”筛选仅保留正常一致的配置分组，再切回“全部”恢复所有分组。
  const filterBar = root.querySelector('.filter-bar')!
  button(filterBar, '一致').click()
  await nextTick()
  expect(root.querySelectorAll('[data-recovery-group]')).toHaveLength(1)
  expect(root.querySelector('[data-recovery-group="config"]')).not.toBeNull()

  // 点击“其他”仅保留排除项等非一致非异常条目，验证筛选口径准确。
  button(filterBar, '其他').click()
  await nextTick()
  expect(root.querySelectorAll('[data-recovery-group]')).toHaveLength(1)

  // 切回“全部”恢复所有非空业务大类，不丢失受保护项目。
  button(filterBar, '全部').click()
  await nextTick()
  expect(root.querySelectorAll('[data-recovery-group]')).toHaveLength(2)

  // 便携备份与归档历史统一收纳在次级工具区，并明确标注有限范围与只读边界。
  expect(root.querySelector('.utility-group')).not.toBeNull()
  expect(root.textContent).toContain('有限范围备份')
  expect(root.textContent).toContain('只读归档 · 非活动任务')
})
