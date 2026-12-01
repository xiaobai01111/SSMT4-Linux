import { expect, test, vi } from 'vitest'
import { nextTick, ref } from 'vue'
import DataRecoverySettings from '@/components/settings/maintenance/DataRecoverySettings.vue'
import SettingsView from '@/views/SettingsView.vue'
import type { MetadataItem, MetadataStatus, ProtonReply } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, notice } from './dom'

type Bridge = NonNullable<Window['ssmt4Desktop']>['metadata']

// 回执使用宿主可公开的字段；页面不应接触可信内容或任意目标路径。
const global: MetadataItem = {
  id: 'global-trusted', kind: 'config-global', key: 'global', state: 'changed', fields: ['language', 'theme'],
  generation: 3, source: 'trusted', actions: ['restore', 'accept'], needsConfiguration: ['environment secret'],
}
const profile: MetadataItem = {
  id: 'profile-current', kind: 'game_launch_profiles', key: 'demo', state: 'added', fields: [], generation: 0, actions: ['accept'],
}
// 缺失依然可以经用户明确确认接受，不能与单纯的当前值变更混用文案。
const missing: MetadataItem = {
  id: 'missing', kind: 'config-game', key: 'another-game', state: 'missing', fields: [], generation: 2, actions: ['restore', 'accept'],
}
const blocked: MetadataItem = {
  id: 'blocked', kind: 'installed-game', key: 'demo-install', state: 'unavailable', fields: [], generation: 1,
  actions: [], reason: '安装本体标识已改变；未重新登记',
}
// 就算回执列出 restore，在途中也不能让用户提交一项无法离线协调的操作。
const runtime: MetadataItem = {
  id: 'runtime', kind: 'installed-component', key: 'proton:demo', state: 'runtime-pending', fields: [], generation: 1, actions: ['restore'],
}
const database: MetadataItem = {
  id: 'schema', kind: 'database', key: 'schema', state: 'missing', fields: [], generation: 1, actions: ['restore'],
  reason: '业务库文件缺失，不能接受删除',
}
const report: MetadataStatus = {
  reportId: 'initial-check', directory: '/home/example/.SSMT4-Linux/Metadata', startedAt: 1712345000, closedAt: 1712344000,
  interrupted: true, mode: 'recovery', pending: false, items: [global, profile, missing, blocked, runtime, database],
}

// 默认回执可立即完成；有在途时序的用例逐笔换成可控的 Promise。
function host(value = report) {
  const pending = { ...value, pending: true }
  return {
    status: vi.fn<Bridge['status']>().mockResolvedValue({ value }),
    check: vi.fn<Bridge['check']>().mockResolvedValue({ value }),
    plan: vi.fn<Bridge['plan']>().mockResolvedValue({ value: pending }),
    cancel: vi.fn<Bridge['cancel']>().mockResolvedValue({ value }),
    restart: vi.fn<Bridge['restart']>().mockResolvedValue({ value: pending }),
    history: vi.fn<Bridge['history']>().mockResolvedValue({ value: { rows: [], nextCursor: null } }),
  }
}

async function mount(metadata = host()) {
  return mountSurface(DataRecoverySettings, { globals: { ssmt4Desktop: { metadata } } })
}

function control(root: ParentNode, action: string) {
  return root.querySelector<HTMLButtonElement>(`#metadata-${action}`)!
}

function row(root: ParentNode, kind: string, source = 'trusted') {
  return root.querySelector<HTMLTableRowElement>(`[data-kind="${kind}"][data-source="${source}"]`)!
}

function option(root: ParentNode, action: string) {
  return root.querySelector<HTMLInputElement>(`input[value="${action}"]`)!
}

// 等待真实 dialog 启动，不能拿 DOM 中预先渲染的隐藏节点当作已确认。
async function confirmation(root: ParentNode, action: 'plan' | 'restart') {
  control(root, action).click()
  return vi.waitFor(() => {
    const dialog = root.querySelector<HTMLDialogElement>('#metadata-confirmation[open]')
    expect(dialog).not.toBeNull()
    return dialog!
  })
}

// 双入口分别覆盖无桥网页和宿主强制的受限路由。
// 不能因为识别了异常处理深链接就请求普通业务数据。
test('运维深链接在网页只显示桌面可用说明，不启动空恢复流程', async () => {
  const { root } = await mountSurface(SettingsView, { path: '/settings?section=data-recovery' })
  expect(root.querySelector('#settings-menu-maintenance [aria-current="page"]')?.textContent).toContain('异常处理')
  expect(root.querySelector('#settings-page-heading')?.textContent).toBe('异常处理')
  expect(root.textContent).toContain('异常处理仅在桌面应用中可用。')
  expect(root.querySelector('dialog, #metadata-check, #metadata-plan, #metadata-history')).toBeNull()
})

test('受限模式强制显示真实异常处理页，不能从设置导航进入业务子页', async () => {
  const metadata = host()
  const systemInfo = vi.fn()
  const { root, router } = await mountSurface(SettingsView, {
    path: '/settings?section=system-info', globals: { useState: () => ref(true), ssmt4Desktop: { metadata, systemInfo } },
  })
  // 判定受限导航后仍使用原设置页，而不是另一个跳过路由保护的占位窗口。
  await vi.waitFor(() => expect(root.querySelector('#settings-page-heading')?.textContent).toBe('异常处理'))
  expect(root.querySelector('#settings-heading')).toBeNull()
  // 路由变化不能重新启用正常设置的 IPC。
  await router.push('/settings?section=general')
  expect(root.querySelector('#settings-page-heading')?.textContent).toBe('异常处理')
  expect(metadata.status).toHaveBeenCalledTimes(1)
  expect(systemInfo).not.toHaveBeenCalled()
})

test('逐项比较显示报告时间、差异、已知原因与可用方向；混合方向必须明确确认', async () => {
  const metadata = host()
  const save = Promise.withResolvers<ProtonReply<MetadataStatus>>()
  // 暂停宿主回执，分别观察发送前、在途和收到待办之后的界面。
  metadata.plan.mockReturnValueOnce(save.promise)
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(row(root, 'config-global')).toBeTruthy())
  const config = row(root, 'config-global')
  expect(root.textContent).toContain(report.directory)
  expect(root.textContent).toContain(new Date(report.startedAt! * 1000).toLocaleString('zh-CN'))
  expect(root.textContent).toContain(new Date(report.closedAt! * 1000).toLocaleString('zh-CN'))
  expect(root.textContent).toContain('上次会话未正常关闭。')
  expect(config.textContent).toContain('差异字段（2 项）： language · theme')
  // 秘密只以待配置的字段角色出现，不允许携带实际字段值。
  expect(config.textContent).toContain('可信代次 3')
  expect(config.textContent).toContain('需重新配置： environment secret')
  expect(row(root, 'installed-game').textContent).toContain(blocked.reason)
  expect(row(root, 'installed-game').querySelector('input')).toBeNull()
  expect(row(root, 'installed-component').textContent).toContain('有未结运行操作')
  expect(row(root, 'installed-component').querySelector('input')).toBeNull()
  expect(option(row(root, 'database'), 'accept')).toBeNull()
  // 覆盖必须由用户逐项选择；没有缺省方向，也不能提交空计划。
  expect(option(row(root, 'game_launch_profiles'), 'restore')).toBeNull()
  expect(root.querySelectorAll('input[value="restore"]:checked, input[value="accept"]:checked')).toHaveLength(0)
  expect(control(root, 'plan').disabled).toBe(true)

  option(config, 'restore').click()
  option(row(root, 'game_launch_profiles'), 'accept').click()
  option(row(root, 'config-game'), 'accept').click()
  // 确认页使用已经选择的范围；仍无权进行的安装项不能一并提交。
  await nextTick()
  const dialog = await confirmation(root, 'plan')
  expect(dialog.textContent).toContain('从元数据还原 — 全局配置: global')
  expect(dialog.textContent).toContain('接受当前数据 — 游戏启动配置: demo')
  // 返回只关闭确认层，不能把预览动作当作宿主计划。
  expect(dialog.textContent).toContain('接受删除 — 游戏配置: another-game')
  expect(dialog.textContent).not.toContain('demo-install')
  button(dialog, '返回').click()
  expect(metadata.plan).not.toHaveBeenCalled()
  expect(dialog.open).toBe(false)

  await confirmation(root, 'plan')
  control(dialog, 'confirm').click()
  // 计划已送达而宿主尚未接受时，不允许重发或提前启动重启。
  await vi.waitFor(() => expect(metadata.plan).toHaveBeenCalledExactlyOnceWith({ reportId: report.reportId, items: [
    { id: global.id, action: 'restore' }, { id: profile.id, action: 'accept' }, { id: missing.id, action: 'accept' },
  ] }))
  expect(control(root, 'plan').disabled).toBe(true)
  expect(control(root, 'check').disabled).toBe(true)
  control(root, 'plan').click()
  expect(metadata.plan).toHaveBeenCalledTimes(1)
  expect(control(root, 'restart')).toBeNull()
  save.resolve({ value: { ...report, pending: true } })
  await vi.waitFor(() => expect(control(root, 'restart')).not.toBeNull())
  expect(metadata.restart).not.toHaveBeenCalled()
})

test('备份来源与可信副本互斥，存储位置只能单独选择', async () => {
  const backup: MetadataItem = { ...global, id: 'global-backup', source: 'backup', actions: ['restore'] }
  // 备份和可信代次虽然是不同的报告 ID，但代表相同目标。
  const layout: MetadataItem = { ...global, id: 'layout', kind: 'layout', key: 'active' }
  const metadata = host({ ...report, items: [backup, global, layout] })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(row(root, 'config-global', 'backup')).toBeTruthy())
  const fallback = row(root, 'config-global', 'backup')
  expect(fallback.textContent).toContain('已校验的 .bak 备份')
  expect(option(fallback, 'accept')).toBeNull()
  option(row(root, 'config-global'), 'accept').click()
  // 两次用户输入分属不同事件循环；先证明可信方向生效，再切换到备份。
  await nextTick()
  expect(option(row(root, 'config-global'), 'accept').checked).toBe(true)
  option(fallback, 'restore').click()
  option(row(root, 'layout'), 'restore').click()
  // 布局改变会影响其他项的活动位置，必须先单独处理。
  await nextTick()
  expect(option(row(root, 'config-global'), 'skip').checked).toBe(true)
  expect(control(root, 'plan').disabled).toBe(true)
  expect(root.textContent).toContain('请单独处理存储位置')
  option(row(root, 'layout'), 'skip').click()
  await nextTick()
  const dialog = await confirmation(root, 'plan')
  expect(dialog.textContent).toContain('从已校验的 .bak 还原')
  control(dialog, 'confirm').click()
  expect(metadata.plan).toHaveBeenCalledExactlyOnceWith({ reportId: report.reportId, items: [{ id: backup.id, action: 'restore' }] })
})

test('过期报告不留下待办或选择；重新校验后只提交新报告的标识', async () => {
  const metadata = host()
  const fresh = { ...report, reportId: 'fresh-check', items: [{ ...global, id: 'fresh-global' }] }
  // 宿主拒绝过期报告后，既不能沿用旧项目 ID，也不能暴露底层异常原文。
  metadata.plan.mockResolvedValueOnce({ error: 'stale before apply', errorCode: 'METADATA_REPORT_STALE', operationId: 'a-1-b' })
  metadata.check.mockResolvedValueOnce({ value: fresh })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(row(root, 'config-global')).toBeTruthy())
  option(row(root, 'config-global'), 'restore').click()
  await nextTick()
  control(await confirmation(root, 'plan'), 'confirm').click()
  await vi.waitFor(() => expect(notice('报告已过期，请重新校验并查看新报告后继续。 [诊断 a-1-b]')).toBeDefined())
  expect(control(root, 'cancel')).toBeNull()
  expect(control(root, 'restart')).toBeNull()
  expect(control(root, 'plan').disabled).toBe(true)
  expect(row(root, 'config-global').querySelector('fieldset')?.disabled).toBe(true)
  expect(option(row(root, 'config-global'), 'skip').checked).toBe(true)
  expect(root.textContent).not.toContain('stale before apply')

  // 复查返回了新报告，不能把旧的方向选择迁移过去。
  control(root, 'check').click()
  await vi.waitFor(() => expect(root.querySelector('input[name="fresh-global"]')).not.toBeNull())
  expect(option(row(root, 'config-global'), 'skip').checked).toBe(true)
  option(row(root, 'config-global'), 'accept').click()
  await nextTick()
  control(await confirmation(root, 'plan'), 'confirm').click()
  expect(metadata.plan).toHaveBeenLastCalledWith({ reportId: 'fresh-check', items: [{ id: 'fresh-global', action: 'accept' }] })
})

test('取消和重启以宿主待办为准，取消重启确认不触发宿主操作', async () => {
  const metadata = host({ ...report, pending: true })
  const cancel = Promise.withResolvers<ProtonReply<MetadataStatus>>()
  metadata.cancel.mockReturnValueOnce(cancel.promise)
  // 挂起取消回执，确认页面不根据本地点击乐观清空待办。
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(control(root, 'restart')).not.toBeNull())
  expect(control(root, 'plan')).toBeNull()
  expect(root.textContent).toContain('有一个已保存的数据恢复待办。')
  expect(root.textContent).not.toContain('尚未更改活动数据')
  const dialog = await confirmation(root, 'restart')
  expect(dialog.textContent).toContain('重新核对已保存的待办')
  button(dialog, '返回').click()
  expect(metadata.restart).not.toHaveBeenCalled()

  control(root, 'cancel').click()
  await nextTick()
  expect(metadata.cancel).toHaveBeenCalledExactlyOnceWith()
  expect(control(root, 'cancel').disabled).toBe(true)
  expect(control(root, 'restart').disabled).toBe(true)
  cancel.resolve({ value: report })
  // 回执确认取消后清掉原来的选择，再用当前报告重新提交。
  await vi.waitFor(() => expect(control(root, 'restart')).toBeNull())
  expect(option(row(root, 'config-global'), 'skip').checked).toBe(true)
  option(row(root, 'config-global'), 'restore').click()
  await nextTick()
  control(await confirmation(root, 'plan'), 'confirm').click()
  await vi.waitFor(() => expect(control(root, 'restart')).not.toBeNull())
  control(await confirmation(root, 'restart'), 'confirm').click()
  expect(metadata.restart).toHaveBeenCalledExactlyOnceWith()
})

test('恢复库不可读时解释原因，不提供空待办；重新校验读取宿主当前结果', async () => {
  // 空报告和不可读报告都没有可执行项，但两者的解释必须不同。
  const metadata = host()
  metadata.status.mockResolvedValueOnce({ value: { ...report, reportId: '', startedAt: null, closedAt: null, interrupted: null, items: [{
    id: 'repository', kind: 'metadata', key: 'index', state: 'unavailable', fields: [], generation: 0, actions: [], reason: '恢复库索引摘要不匹配',
  }] } })
  metadata.check.mockResolvedValueOnce({ value: { ...report, mode: 'normal', interrupted: false, items: [] } })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(root.textContent).toContain('恢复库索引摘要不匹配'))
  // 运行时没有历史数据请求；只有用户打开归档时才开始分页。
  expect(root.textContent).toContain('未记录')
  expect(root.querySelector('#metadata-plan, #metadata-restart, input')).toBeNull()
  expect(metadata.history).not.toHaveBeenCalled()
  control(root, 'check').click()
  await vi.waitFor(() => expect(root.textContent).toContain('本次报告没有条目。'))
  expect(root.textContent).not.toContain('恢复库索引摘要不匹配')
  expect(root.textContent).toContain('没有记录到会话中断。')
})

test('按业务大类标题分组并折叠一致项，异常子组优先展开且支持一键展开折叠', async () => {
  const consistentBookmark: MetadataItem = {
    id: 'bookmarks-ok', kind: 'browser-bookmarks', key: 'file://', state: 'consistent', fields: [], generation: 2, actions: [],
  }
  const consistentGame: MetadataItem = {
    id: 'game-ok', kind: 'config-game', key: 'ok-game', state: 'consistent', fields: [], generation: 1, actions: [],
  }
  const unknownItem: MetadataItem = {
    id: 'future-item', kind: 'future-custom', key: 'ext', state: 'consistent', fields: [], generation: 1, actions: [],
  }
  const metadata = host({ ...report, items: [consistentGame, profile, consistentBookmark, global, unknownItem] })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(root.querySelector('[data-recovery-group="games"]')).not.toBeNull())

  const groupEl = (id: string) => root.querySelector<HTMLElement>(`[data-recovery-group="${id}"]`)!
  const groupBtn = (id: string) => groupEl(id).querySelector<HTMLButtonElement>('.recovery-group__trigger')!
  const kindEl = (kind: string) => root.querySelector<HTMLElement>(`[data-recovery-kind="${kind}"]`)!
  const kindBtn = (kind: string) => kindEl(kind).querySelector<HTMLButtonElement>('.kind-cluster__trigger')!
  const toggleAll = root.querySelector<HTMLButtonElement>('#metadata-toggle-groups')!

  // 含异常的大类默认展开，全一致的大类与兜底组默认折叠。
  expect(groupBtn('config').getAttribute('aria-expanded')).toBe('true')
  expect(groupBtn('games').getAttribute('aria-expanded')).toBe('true')
  expect(groupBtn('browser').getAttribute('aria-expanded')).toBe('false')
  expect(groupBtn('other').getAttribute('aria-expanded')).toBe('false')
  expect(groupEl('browser').textContent).toContain('全部一致')
  expect(groupEl('games').textContent).toContain('1 项需关注')

  // 混合大类内含异常的子组排在前面且默认展开，全一致子组默认折叠。
  const gameKinds = [...groupEl('games').querySelectorAll<HTMLElement>('[data-recovery-kind]')].map(el => el.dataset.recoveryKind)
  expect(gameKinds).toEqual(['game_launch_profiles', 'config-game'])
  expect(kindBtn('game_launch_profiles').getAttribute('aria-expanded')).toBe('true')
  expect(kindBtn('config-game').getAttribute('aria-expanded')).toBe('false')

  // 点击全一致大类一次即可直接展开看到条目，无需二次展开子类；点击折叠子类也可单独控制。
  groupBtn('browser').click()
  await nextTick()
  expect(groupBtn('browser').getAttribute('aria-expanded')).toBe('true')
  expect(kindEl('browser-bookmarks').querySelector<HTMLElement>('.table-panel')?.style.display).not.toBe('none')

  kindBtn('config-game').click()
  await nextTick()
  expect(kindBtn('config-game').getAttribute('aria-expanded')).toBe('true')

  // 选择操作后在大类和子类标题上显示已选计数；全部展开/折叠按钮可同步切换全部层级。
  option(row(root, 'config-global'), 'restore').click()
  await nextTick()
  expect(groupEl('config').textContent).toContain('已选 1 项')

  expect(toggleAll.textContent?.trim()).toBe('全部展开')
  toggleAll.click()
  await nextTick()
  expect(groupBtn('other').getAttribute('aria-expanded')).toBe('true')
  expect(toggleAll.textContent?.trim()).toBe('全部折叠')

  toggleAll.click()
  await nextTick()
  expect(groupBtn('config').getAttribute('aria-expanded')).toBe('false')
  expect(groupBtn('games').getAttribute('aria-expanded')).toBe('false')
  expect(groupBtn('browser').getAttribute('aria-expanded')).toBe('false')
  expect(toggleAll.textContent?.trim()).toBe('全部展开')
})
