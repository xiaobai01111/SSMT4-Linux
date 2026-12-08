import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import SettingsView from '@/views/SettingsView.vue'
import type { MetadataItem, MetadataStatus, ProtonReply } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button } from './dom'
import { control, option, row } from './recoveryFixtures'
import { blocked, confirmation, gameConfig, host, missing, mount, profile, queued, report } from './recoveryReportFixtures'

// 网页只展示可用性说明；桌面隔离 Chromium 也保留普通设置导航。
test('运维深链接在网页只显示桌面可用说明，不启动空恢复流程', async () => {
  const { root } = await mountSurface(SettingsView, { path: '/settings?section=data-recovery' })
  expect(root.querySelector('#settings-menu-maintenance [aria-current="page"]')?.textContent).toContain('异常处理')
  await vi.waitFor(() => expect(root.querySelector('#settings-page-heading')?.textContent).toBe('异常处理'))
  expect(root.textContent).toContain('异常处理仅在桌面应用中可用。')
  expect(root.querySelector('dialog, #metadata-check, #metadata-plan, #metadata-history, #diagnostic-report-preview')).toBeNull()
})

test('隔离 Chromium 的桌面可读恢复报告，仍可导航到普通设置', async () => {
  const metadata = host()
  const { root, router } = await mountSurface(SettingsView, {
    // 保留桌面恢复桥和单独的路由入口，浏览器预览不是同一种降级场景。
    path: '/settings?section=data-recovery', globals: { ssmt4Desktop: { metadata, recovery: true, databaseReady: true } },
  })
  await vi.waitFor(() => expect(root.textContent).toContain(report.directory))
  expect(root.querySelector('#settings-heading')).not.toBeNull()
  await router.push('/settings?section=general')
  expect(root.querySelector('#settings-menu-general [aria-current="page"]')).not.toBeNull()
  expect(root.textContent).not.toContain(report.directory)
})

test('逐项比较显示报告时间、差异、已知原因与可用方向；混合方向必须明确确认', async () => {
  const metadata = host()
  const save = Promise.withResolvers<ProtonReply<MetadataStatus>>()
  // 暂停宿主回执，分别观察发送前、在途和收到待办之后的界面。
  metadata.plan.mockReturnValueOnce(save.promise)
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(row(root, 'config-game', { key: 'demo' })).toBeTruthy())
  const config = row(root, 'config-game', { key: 'demo' })
  expect(root.textContent).toContain(report.directory)
  expect(root.textContent).toContain(new Date(report.startedAt! * 1000).toLocaleString('zh-CN'))
  expect(root.textContent).toContain(new Date(report.closedAt! * 1000).toLocaleString('zh-CN'))
  expect(root.textContent).toContain('上次会话未正常关闭。')
  expect(config.textContent).toContain('差异字段（2 项）： display_mode · resolution')
  // 秘密只以待配置的字段角色出现，不允许携带实际字段值。
  expect(config.textContent).toContain('可信代次 3')
  expect(config.textContent).toContain('需重新配置： environment secret')
  // 不可用安装仍有证据可读，运行等待也不意味着可以授权还原。
  expect(row(root, 'installed-game').textContent).toContain(blocked.reason)
  expect(row(root, 'installed-game').querySelector('input')).toBeNull()
  expect(row(root, 'installed-component').textContent).toContain('有未结运行操作')
  expect(row(root, 'installed-component').querySelector('input, button, a')).toBeNull()
  // 业务库消失须另行预览重建，而不是接受结构的删除。
  expect(option(row(root, 'database'), 'accept')).toBeNull()
  // 覆盖必须由用户逐项选择；没有缺省方向，也不能提交空计划。
  expect(option(row(root, 'game_launch_profiles'), 'restore')).toBeNull()
  expect(root.querySelectorAll('input[value="restore"]:checked, input[value="accept"]:checked')).toHaveLength(0)
  expect(control(root, 'plan').disabled).toBe(true)

  option(config, 'restore').click()
  option(row(root, 'game_launch_profiles'), 'accept').click()
  option(row(root, 'config-game', { key: 'another-game' }), 'accept').click()
  // 确认页使用已经选择的范围；仍无权进行的安装项不能一并提交。
  await nextTick()
  const dialog = await confirmation(root, 'plan')
  expect(dialog.textContent).toContain('从元数据还原 — 启动器游戏配置: demo')
  expect(dialog.textContent).toContain('接受当前数据 — 游戏启动配置: demo')
  // 返回只关闭确认层，不能把预览动作当作宿主计划。
  expect(dialog.textContent).toContain('接受删除 — 启动器游戏配置: another-game')
  expect(dialog.textContent).not.toContain('demo-install')
  button(dialog, '返回').click()
  expect(metadata.plan).not.toHaveBeenCalled()
  expect(dialog.open).toBe(false)

  await confirmation(root, 'plan')
  control(dialog, 'confirm').click()
  // 计划已送达而宿主尚未接受时，不允许重发或提前启动重启。
  await vi.waitFor(() => expect(metadata.plan).toHaveBeenCalledExactlyOnceWith({ reportId: report.reportId, items: [
    { id: gameConfig.id, action: 'restore' }, { id: profile.id, action: 'accept' }, { id: missing.id, action: 'accept' },
  ] }))
  expect(control(root, 'plan').disabled).toBe(true)
  expect(control(root, 'check').disabled).toBe(true)
  control(root, 'plan').click()
  expect(metadata.plan).toHaveBeenCalledTimes(1)
  expect(control(root, 'restart')).toBeNull()
  expect(root.querySelector('#metadata-plan-progress')).toBeNull()
  // 只有接收排队回执后才展示进度；每条选中项目此时都尚未核对。
  save.resolve({ value: queued })
  await vi.waitFor(() => expect(root.querySelector('#metadata-plan-progress[data-phase="queued"]')?.textContent).toContain('已排队'))
  expect(root.querySelectorAll('#metadata-plan-progress [data-verified="false"]')).toHaveLength(3)
  expect(control(root, 'restart').disabled).toBe(false)
  expect(metadata.restart).not.toHaveBeenCalled()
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
  // 混合样本包含已识别的一致项和未知类型，分别验证分组和兜底折叠。
  const consistentBookmark: MetadataItem = {
    id: 'bookmarks-ok', kind: 'browser-bookmarks', key: 'file://', state: 'consistent', fields: [], generation: 2, actions: [],
  }
  const consistentGame: MetadataItem = {
    id: 'game-ok', kind: 'config-game', key: 'ok-game', state: 'consistent', fields: [], generation: 1, actions: [],
  }
  const workspace: MetadataItem = {
    id: 'workspace-ok', kind: 'config-home-games', key: 'global', state: 'consistent', fields: [], generation: 1, actions: [],
  }
  const unknownItem: MetadataItem = {
    id: 'future-item', kind: 'future-custom', key: 'ext', state: 'consistent', fields: [], generation: 1, actions: [],
  }
  const metadata = host({ ...report, items: [consistentGame, profile, consistentBookmark, workspace, unknownItem] })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(root.querySelector('[data-recovery-group="games"]')).not.toBeNull())

  const groupEl = (id: string) => root.querySelector<HTMLElement>(`[data-recovery-group="${id}"]`)!
  const groupBtn = (id: string) => groupEl(id).querySelector<HTMLButtonElement>('.recovery-group__trigger')!
  const kindEl = (kind: string) => root.querySelector<HTMLElement>(`[data-recovery-kind="${kind}"]`)!
  const kindBtn = (kind: string) => kindEl(kind).querySelector<HTMLButtonElement>('.kind-cluster__trigger')!
  const toggleAll = root.querySelector<HTMLButtonElement>('#metadata-toggle-groups')!

  // 含异常的大类默认展开，全一致的大类与兜底组默认折叠。
  expect(groupBtn('games').getAttribute('aria-expanded')).toBe('true')
  expect(groupBtn('browser').getAttribute('aria-expanded')).toBe('false')
  expect(groupBtn('other').getAttribute('aria-expanded')).toBe('false')
  expect(groupEl('browser').textContent).toContain('全部一致')
  expect(groupEl('games').textContent).toContain('1 项需关注')

  // 混合大类内含异常的子组排在前面且默认展开，全一致子组默认折叠。
  const gameKinds = [...groupEl('games').querySelectorAll<HTMLElement>('[data-recovery-kind]')].map(el => el.dataset.recoveryKind)
  expect(gameKinds).toEqual(['game_launch_profiles', 'config-game', 'config-home-games'])
  expect(kindBtn('config-home-games').textContent).toContain('首页游戏工作区')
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
  option(row(root, 'game_launch_profiles'), 'accept').click()
  await nextTick()
  expect(groupEl('games').textContent).toContain('已选 1 项')

  expect(toggleAll.textContent?.trim()).toBe('全部展开')
  toggleAll.click()
  await nextTick()
  expect(groupBtn('other').getAttribute('aria-expanded')).toBe('true')
  expect(toggleAll.textContent?.trim()).toBe('全部折叠')

  toggleAll.click()
  await nextTick()
  expect(groupBtn('games').getAttribute('aria-expanded')).toBe('false')
  expect(groupBtn('browser').getAttribute('aria-expanded')).toBe('false')
  expect(toggleAll.textContent?.trim()).toBe('全部展开')
})
