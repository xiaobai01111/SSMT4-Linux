import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import type { MetadataItem } from '@/desktop/bridge'
import { defaults } from '@/desktop/preferences'
import { usePreferencesStore } from '@/stores/preferences'
import { control, option, row } from './recoveryFixtures'
import { confirmation, gameConfig, host, missing, mount, profile, report } from './recoveryReportFixtures'

test('备份来源与可信副本互斥，存储位置只能单独选择', async () => {
  // 同一目标既有可信副本又有文件备份，二者可见但不能形成两笔写入。
  const backup: MetadataItem = { ...gameConfig, id: 'game-backup', source: 'backup', actions: ['restore'] }
  // 备份和可信代次虽然是不同的报告 ID，但代表相同目标。
  const layout: MetadataItem = { ...gameConfig, id: 'layout', kind: 'layout', key: 'active' }
  const metadata = host({ ...report, items: [backup, gameConfig, layout] })
  const { root } = await mount(metadata)
  // 按来源定位行，不能用相同的对象类型和键误点可信副本。
  await vi.waitFor(() => expect(row(root, 'config-game', { source: 'backup' })).toBeTruthy())
  const fallback = row(root, 'config-game', { source: 'backup' })
  expect(fallback.textContent).toContain('已校验的 .bak 备份')
  expect(option(fallback, 'accept')).toBeNull()
  option(row(root, 'config-game'), 'accept').click()
  // 两次用户输入分属不同事件循环；先证明可信方向生效，再切换到备份。
  await nextTick()
  expect(option(row(root, 'config-game'), 'accept').checked).toBe(true)
  option(fallback, 'restore').click()
  option(row(root, 'layout'), 'restore').click()
  // 布局改变会影响其他项的活动位置，必须先单独处理。
  await nextTick()
  expect(option(row(root, 'config-game'), 'skip').checked).toBe(true)
  expect(control(root, 'plan').disabled).toBe(true)
  expect(root.textContent).toContain('请单独处理存储位置')
  // 放弃布局后要保留刚选的备份方向，不能恢复已被替代的可信选择。
  option(row(root, 'layout'), 'skip').click()
  await nextTick()
  const dialog = await confirmation(root, 'plan')
  expect(dialog.textContent).toContain('从已校验的 .bak 还原')
  control(dialog, 'confirm').click()
  expect(metadata.plan).toHaveBeenCalledExactlyOnceWith({ reportId: report.reportId, items: [{ id: backup.id, action: 'restore' }] })
})

test('上一代与损坏的最新副本和 .bak 区分；只在确认所选代次和影响后保存', async () => {
  // 最新一代没有可用动作，上一代和 .bak 各有独立授权标识。
  const latest: MetadataItem = {
    id: 'latest-workspace', kind: 'config-home-games', key: 'global', state: 'unavailable',
    generation: 3, source: 'trusted', fields: [], actions: [],
  }
  const previous: MetadataItem = {
    ...latest, id: 'previous-workspace', source: 'previous', state: 'changed', fields: ['home_game_selected'], actions: ['restore'],
  }
  const backup: MetadataItem = { ...previous, id: 'backup-workspace', source: 'backup' }
  const metadata = host({ ...report, items: [latest, previous, backup, gameConfig] })
  const { root, pinia } = await mount(metadata)
  // 三条来源指向同一个全局键；只匹配键会混淆版本与备份。
  const workspace = (source: MetadataItem['source']) => row(root, latest.kind, { key: latest.key, source })
  await vi.waitFor(() => expect(workspace('previous')).not.toBeNull())
  expect(workspace('trusted').textContent).toContain('无法校验')
  expect(workspace('trusted').querySelector('input')).toBeNull()
  expect(workspace('previous').textContent).toContain('已校验的上一代副本（第 2 代）')
  expect(workspace('previous').textContent).not.toContain('可信代次 3')
  expect(option(workspace('previous'), 'accept')).toBeNull()
  expect(workspace('backup').textContent).toContain('已校验的 .bak 备份')
  // 其他游戏配置的可信版本没有损坏，仍可以正常选择处理方向。
  expect(row(root, 'config-game').textContent).toContain('可信代次 3')
  expect(option(row(root, 'config-game'), 'accept')).not.toBeNull()
  expect(option(workspace('previous'), 'restore').checked).toBe(false)
  expect(option(workspace('backup'), 'restore').checked).toBe(false)
  expect(control(root, 'plan').disabled).toBe(true)

  // 先选择备份再选择上一代，验证竞争的不是两个独立配置。
  option(workspace('backup'), 'restore').click()
  await nextTick()
  option(workspace('previous'), 'restore').click()
  await nextTick()
  expect(option(workspace('backup'), 'skip').checked).toBe(true)
  const dialog = await confirmation(root, 'plan')
  const chosen = dialog.querySelector('[data-source="previous"]')!
  // 确认项须披露当前无法精确核验的代次，以及使用旧代次的后果。
  expect(chosen.textContent).toContain('从上一代副本还原（第 2 代） — 首页游戏工作区: global')
  expect(chosen.textContent).toContain('只恢复首页游戏列表和选中的游戏')
  expect(chosen.textContent).toContain('无法校验最新副本（第 3 代）')
  expect(chosen.textContent).toContain('可能丢失第 2 代之后的更改')
  expect(dialog.querySelector('[data-source="backup"]')).toBeNull()
  control(dialog, 'confirm-back').click()
  expect(metadata.plan).not.toHaveBeenCalled()

  // 返回后保留未提交的选择；翻译不应该重置其来源。
  vi.stubGlobal('ssmt4Preferences', { set: async () => ({ ...defaults, language: 'en' }) })
  await usePreferencesStore(pinia).update(['language', 'en'])
  expect(workspace('previous').textContent).toContain('Validated previous generation 2')
  expect(workspace('backup').textContent).toContain('Validated .bak backup')
  expect(workspace('previous').textContent).toContain('the exact changes are unknown')
  const english = await confirmation(root, 'plan')
  expect(english.querySelector('[data-source="previous"]')?.textContent).toContain('Restore from previous generation 2 — Home game workspace: global')
  expect(english.querySelector('#metadata-previous-plan-help')?.textContent).toContain('Newer changes to those items may be lost')
  control(english, 'confirm').click()
  expect(metadata.plan).toHaveBeenCalledExactlyOnceWith({ reportId: report.reportId, items: [{ id: previous.id, action: 'restore' }] })
  expect(metadata.restart).not.toHaveBeenCalled()
})

test('全局整文件还原必须单独确认；返回、Esc 与取消待办均不会应用还原', async () => {
  // 损坏的全局文件同时有字段恢复和整文件恢复途径，恢复范围不能混用。
  const damaged: MetadataItem = {
    id: 'global-corrupted', kind: 'config-home-games', key: 'global', state: 'corrupted',
    source: 'trusted', generation: 3, fields: [], actions: [],
  }
  const fullBackup: MetadataItem = { ...damaged, id: 'global-whole', source: 'fullBackup', actions: ['restore'] }
  const regularBackup: MetadataItem = {
    ...damaged, id: 'global-fields', source: 'backup', state: 'changed', fields: ['home_game_selected'], actions: ['restore'],
  }
  const initial = { ...report, items: [damaged, regularBackup, fullBackup, gameConfig] }
  const metadata = host(initial)
  // 宿主只接受整文件标识；排队回执还不证明原件已替换。
  metadata.plan.mockResolvedValueOnce({ value: { ...initial, pending: true, planProgress: {
    scope: 'items', phase: 'queued', items: [{ kind: fullBackup.kind, key: fullBackup.key, verified: false }],
  } } })
  const { root, pinia } = await mount(metadata)
  const wholeRow = await vi.waitFor(() => {
    const found = row(root, damaged.kind, { source: 'fullBackup' })
    expect(found).not.toBeNull()
    return found
  })
  // 整文件来源没有普通逐项单选，必须从单独的确认按钮进入。
  expect(row(root, damaged.kind).textContent).toContain('文件存在，但格式损坏')
  expect(wholeRow.textContent).toContain('已核验的整文件备份（global.bak）')
  expect(wholeRow.querySelector('input')).toBeNull()
  expect(wholeRow.textContent).toContain('包括私有设置在内的较新更改可能不会保留')
  expect(control(root, 'plan').disabled).toBe(true)
  const regularRow = row(root, damaged.kind, { source: 'backup' })
  option(regularRow, 'restore').click()
  option(row(root, gameConfig.kind), 'accept').click()
  await nextTick()
  // 在普通确认里留下一个选中的按字段还原和一个接受方向作对照。
  const ordinary = await confirmation(root, 'plan')
  expect(ordinary.textContent).toContain('从已校验的 .bak 还原')
  expect(ordinary.textContent).toContain('接受当前数据')
  expect(ordinary.textContent).not.toContain('global.bak')
  control(ordinary, 'confirm-back').click()

  const dialog = await confirmation(root, 'full-backup')
  expect(dialog.textContent).toContain('确认整文件还原全局配置')
  expect(dialog.textContent).toContain('不包含其他选择')
  expect(dialog.textContent).toContain('现有文件将作为原件保留')
  expect(dialog.textContent).not.toContain('接受当前数据')
  expect(dialog.getAttribute('aria-describedby')).toContain('metadata-full-backup-confirm-impact')
  control(dialog, 'confirm-back').click()
  // 退出独立对话框时普通计划草稿仍在，但它不能进入全局整文件提交。
  expect(option(regularRow, 'restore').checked).toBe(true)
  const escape = await confirmation(root, 'full-backup')
  escape.dispatchEvent(new Event('cancel', { cancelable: true }))
  expect(escape.open).toBe(false)
  expect(metadata.plan).not.toHaveBeenCalled()

  vi.stubGlobal('ssmt4Preferences', { set: async () => ({ ...defaults, language: 'en' }) })
  await usePreferencesStore(pinia).update(['language', 'en'])
  const english = await confirmation(root, 'full-backup')
  expect(english.textContent).toContain('This replaces all settings in global.conf with the verified global.bak')
  expect(english.textContent).toContain('does not rewrite per-game settings, installed game files, the app database, or browser data')
  expect(control(english, 'confirm').textContent).toContain('Save whole-file restore plan')
  // 即使普通草稿仍有选择，宿主只接收单独确认的整文件项目。
  control(english, 'confirm').click()
  expect(metadata.plan).toHaveBeenCalledExactlyOnceWith({ reportId: report.reportId, items: [{ id: fullBackup.id, action: 'restore' }] })
  await vi.waitFor(() => expect(control(root, 'cancel').disabled).toBe(false))
  control(root, 'cancel').click()
  await vi.waitFor(() => expect(control(root, 'cancel')).toBeNull())
  expect(metadata.cancel).toHaveBeenCalledExactlyOnceWith()
  expect(metadata.restart).not.toHaveBeenCalled()
})

test('游戏配置格式损坏时仅还原公开设置；可信和备份都必须先说明私有字段风险', async () => {
  // 损坏但可提取公开值、缺失和无法核验分别要求不同的恢复提示。
  const damaged: MetadataItem = {
    ...gameConfig, id: 'game-corrupted', key: 'damaged', state: 'corrupted',
    fields: [], needsConfiguration: ['provider_token'], actions: ['restore'],
  }
  const backup: MetadataItem = { ...damaged, id: 'game-corrupted-backup', source: 'backup', needsConfiguration: [] }
  const unknown: MetadataItem = {
    ...damaged, id: 'game-unverified', key: 'unknown', state: 'unavailable', needsConfiguration: undefined, actions: [],
  }
  const metadata = host({ ...report, items: [damaged, backup, missing, unknown, gameConfig] })
  const { root, pinia } = await mount(metadata)
  await vi.waitFor(() => expect(row(root, damaged.kind, { key: damaged.key })).not.toBeNull())
  const trusted = row(root, damaged.kind, { key: damaged.key })
  const fallback = row(root, damaged.kind, { key: damaged.key, source: 'backup' })
  // 两份副本都无法替用户恢复私有设置，输入控件要关联警告作为描述。
  for (const candidate of [trusted, fallback]) {
    const impact = candidate.querySelector('[data-public-only-impact]')!
    expect(candidate.textContent).toContain('文件存在，但格式损坏')
    expect(impact.textContent).toContain('私有设置或凭据可能需要重新填写')
    expect(impact.textContent).toContain('现有文件将作为原件保留')
    expect(option(candidate, 'restore').getAttribute('aria-describedby')).toBe(impact.id)
  }
  // 不能把可信副本提供的私有字段名称移植到未提供字段角色的备份。
  expect(trusted.textContent).toContain('已知私有字段（仅名称）： provider_token')
  expect(fallback.textContent).not.toContain('已知私有字段')
  expect(row(root, missing.kind, { key: missing.key }).querySelector('.state-badge')?.textContent).toContain('缺失')
  const unavailable = row(root, unknown.kind, { key: unknown.key })
  expect(unavailable.querySelector('.state-badge')?.textContent).toContain('无法校验')
  expect(option(unavailable, 'restore')).toBeNull()
  const healthy = row(root, gameConfig.kind, { key: gameConfig.key })
  expect(healthy.querySelector('[data-public-only-impact]')).toBeNull()

  // 可信来源逐项确认可以列字段名称，但返回并不排队。
  option(trusted, 'restore').click()
  await nextTick()
  const dialog = await confirmation(root, 'plan')
  expect(dialog.querySelector('#metadata-public-only-plan-help')?.textContent).toContain('只会还原公开设置')
  expect(dialog.querySelector('[data-source="trusted"] [data-public-only-roles]')?.textContent).toContain('provider_token')
  control(dialog, 'confirm-back').click()
  expect(metadata.plan).not.toHaveBeenCalled()

  vi.stubGlobal('ssmt4Preferences', { set: async () => ({ ...defaults, language: 'en' }) })
  await usePreferencesStore(pinia).update(['language', 'en'])
  // 切换到备份时，同组另一个可恢复游戏仍可独立选择。
  option(fallback, 'restore').click()
  option(healthy, 'restore').click()
  await nextTick()
  const english = await confirmation(root, 'plan')
  expect(english.querySelector('#metadata-public-only-plan-help')?.textContent).toContain('You may need to re-enter private settings or credentials')
  expect(english.querySelector('[data-public-only-roles]')).toBeNull()
  expect(english.querySelectorAll('.confirm-item')).toHaveLength(2)
  control(english, 'confirm').click()
  expect(metadata.plan).toHaveBeenCalledExactlyOnceWith({
    reportId: report.reportId, items: [{ id: backup.id, action: 'restore' }, { id: gameConfig.id, action: 'restore' }],
  })
})

test('上一代启动配置只还原该游戏的公开设置，并保留当前私有字段', async () => {
  // 不同游戏即使属于同类启动配置，也不得纳入这次上一代还原。
  const latest: MetadataItem = { ...profile, state: 'unavailable', source: 'trusted', generation: 3, actions: [] }
  const previous: MetadataItem = {
    ...latest, id: 'profile-previous', source: 'previous', state: 'changed', actions: ['restore'],
    fields: ['profile.info'], needsConfiguration: ['environment'],
  }
  const other: MetadataItem = { ...profile, key: 'unselected', id: 'unselected-profile' }
  const metadata = host({ ...report, items: [latest, previous, other] })
  const { root, pinia } = await mount(metadata)
  const previousRow = await vi.waitFor(() => {
    const candidate = row(root, profile.kind, { source: 'previous' })
    expect(candidate).not.toBeNull()
    return candidate
  })
  // 启动配置的私有值保留在活动配置里，不用旧代次的值覆盖。
  expect(previousRow.textContent).toContain('当前保存的凭据等私有字段会保留，不会改动其他游戏或已安装文件')
  expect(previousRow.textContent).toContain('不参与还原的私有字段： environment')
  expect(previousRow.textContent).toContain('差异字段（1 项）： profile.info')
  expect(option(previousRow, 'accept')).toBeNull()
  expect(option(previousRow, 'restore').checked).toBe(false)
  expect(control(root, 'plan').disabled).toBe(true)

  option(previousRow, 'restore').click()
  await nextTick()
  const dialog = await confirmation(root, 'plan')
  expect(dialog.textContent).toContain('从上一代副本还原（第 2 代） — 游戏启动配置: demo')
  expect(dialog.textContent).toContain('可能丢失第 2 代之后的更改')
  expect(dialog.textContent).toContain('差异字段（1 项）： profile.info')
  expect(dialog.textContent).not.toContain(other.key)
  control(dialog, 'confirm-back').click()
  expect(metadata.plan).not.toHaveBeenCalled()

  // 重开确认框应保留方向和范围，仅重新翻译警告。
  vi.stubGlobal('ssmt4Preferences', { set: async () => ({ ...defaults, language: 'en' }) })
  await usePreferencesStore(pinia).update(['language', 'en'])
  expect(previousRow.textContent).toContain('Private fields excluded from recovery: environment')
  const english = await confirmation(root, 'plan')
  expect(english.textContent).toContain('Restore from previous generation 2 — Game launch profile: demo')
  expect(english.textContent).toContain('keeps private fields already saved, including credentials')
  expect(english.textContent).toContain('may discard changes made after generation 2')
  control(english, 'confirm').click()
  expect(metadata.plan).toHaveBeenCalledExactlyOnceWith({ reportId: report.reportId, items: [{ id: previous.id, action: 'restore' }] })
  expect(metadata.restart).not.toHaveBeenCalled()
})
