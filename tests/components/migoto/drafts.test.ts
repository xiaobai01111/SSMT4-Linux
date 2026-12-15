import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import MigotoSettings from '@/components/settings/migoto/MigotoSettings.vue'
import type { MigotoSnapshot } from '@/features/mods/migoto'
import { notice } from '../games/fixtures'
import { mountSurface } from '../support/mount'
import { action, at, desktopMigoto, expectFailure, failure, field, gimi, options, setValue, snapshot, srmi, t, taskId } from './fixtures'

test('保存规范化的导入器设置，同时保留宿主确认前的新编辑', async () => {
  const migoto = desktopMigoto()
  const pending = Promise.withResolvers<MigotoSnapshot>()
  migoto.save.mockReturnValueOnce(pending.promise)
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto } } })
  const args = await vi.waitFor(() => field<HTMLInputElement>(root, 'migoto.bridge.arguments'))
  const save = action(root, 'migoto.actions.save'), reset = action(root, 'migoto.actions.reset')
  // 未编辑的初始快照既不需要保存，也不应允许丢弃。
  expect(save.disabled).toBe(true)
  expect(reset.disabled).toBe(true)
  // 受管路径从宿主任务号派生，不能把超过安全整数范围的编号转换为数字。
  const managed = [`Game/${taskId}/Mod/DX11/Mods`, `3DMigoto/${taskId}`, `3DMigoto/${taskId}/Importer`,
    `3DMigoto/${taskId}/Importer/d3dx.ini`, `Game/${taskId}/Mod/DX11/ShaderFixes`]
  expect([...root.querySelectorAll('.managed-path')].map(el => el.textContent)).toEqual(managed.map(path => `/launcher/data/${path}`))

  // 同一次保存合并分区中的编辑，但不把受管任务路径写入导入器配置。
  await setValue(field(root, 'migoto.injection.method'), 'direct', 'change')
  field<HTMLInputElement>(root, 'migoto.advanced.forceRendering').click()
  await setValue(field(root, 'migoto.paths.libraryDirectory'), '/mods/xxmi')
  await setValue(field(root, 'migoto.bridge.method'), 'shell', 'change')
  await setValue(field(root, 'migoto.bridge.priority'), 'high', 'change')
  await setValue(args, '--first')
  const delay = field<HTMLInputElement>(root, 'migoto.bridge.delay')
  const timeout = field<HTMLInputElement>(root, 'migoto.advanced.timeout')
  const less = action(root, 'migoto.advanced.timeoutDecrease'), more = action(root, 'migoto.advanced.timeoutIncrease')
  // 数字输入越界时按 IPC 单位归一化；按钮也不能把已达边界的值继续推远。
  await setValue(delay, '3000000000')
  await setValue(delay, '3000000000', 'change')
  expect(delay.value).toBe('2147483647')
  less.click()
  await nextTick()
  expect(timeout.value).toBe('1')
  expect(less.disabled).toBe(true)
  more.click()
  await nextTick()
  expect(timeout.value).toBe('2')
  await setValue(timeout, '9999999')
  await setValue(timeout, '9999999', 'change')
  expect(timeout.value).toBe('2147483')
  expect(more.disabled).toBe(true)

  // 高级选项计数与保存使用归一化后的草稿，而不是输入框曾接受的越界文本。
  const settings = { ...options, injection: 'direct', forceRendering: true, libraryDirectory: '/mods/xxmi',
    method: 'shell', priority: 'high', arguments: '--first', delay: 2147483647, timeout: 2147483 } as const
  expect(root.textContent).toContain(t('migoto.advanced.enabledCount', { count: 1, total: 6 }))
  save.click()
  await nextTick()
  expect(migoto.save).toHaveBeenCalledExactlyOnceWith({ importer: gimi.id, settings })
  expect(save.disabled).toBe(true)
  expect(reset.disabled).toBe(true)

  // 保存的是点击时的快照。数值回执到达前继续编辑参数，不应被旧内容覆盖。
  await setValue(args, '--during-save')
  pending.resolve({ ...snapshot, importers: [{ ...gimi, options: settings }, srmi] })
  await notice(t('migoto.actions.saved', { importer: gimi.name }))
  expect(args.value).toBe('--during-save')
  expect(save.disabled).toBe(false)
  // 重置只丢弃回执后的编辑，恢复为宿主刚保存的版本，而非初始值。
  reset.click()
  await nextTick()
  expect(args.value).toBe('--first')
  expect(save.disabled).toBe(true)
  expect(migoto.save).toHaveBeenCalledTimes(1)
})

test('切换导入器时分别保留草稿，刷新失败可重试且不会覆盖草稿', async () => {
  const migoto = desktopMigoto()
  migoto.read.mockResolvedValueOnce(snapshot).mockRejectedValueOnce(failure)
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto } } })
  const importer = await vi.waitFor(() => field<HTMLSelectElement>(root, 'migoto.injection.importer'))
  const args = () => field<HTMLInputElement>(root, 'migoto.bridge.arguments')
  // 两份草稿对应不同导入器，切换选择触发读取而不是提交第一份草稿。
  await setValue(args(), '--genshin-draft')
  await setValue(importer, srmi.id, 'change')
  const alert = await vi.waitFor(() => at(root, '[role="alert"]'))
  expectFailure(alert, 'migoto.readFailed')
  expect(importer.selectedOptions[0]?.textContent?.trim()).toBe(t('migoto.injection.unregisteredGame', { gameId: srmi.gameId }))
  expect(args().value).toBe('')
  // 没有安装记录时不提供虚构路径，也没有可执行的部署操作。
  expect(root.textContent).not.toContain('<taskID>')
  expect(action(root, 'migoto.panel.openFolder').disabled).toBe(true)
  expect(root.textContent).toContain(t('migoto.deployment.noGameInstall'))
  expect(root.querySelector('.deploy-actions')).toBeNull()
  await setValue(args(), '--star-rail-draft')
  action(alert, 'settings.retry').click()
  await vi.waitFor(() => expect(root.querySelector('[role="alert"]')).toBeNull())
  expect(args().value).toBe('--star-rail-draft')
  // 成功刷新也不能覆盖另一导入器的未保存修改。
  await setValue(importer, gimi.id, 'change')
  expect(args().value).toBe('--genshin-draft')
  await setValue(importer, srmi.id, 'change')
  expect(args().value).toBe('--star-rail-draft')
  expect(migoto.read).toHaveBeenCalledTimes(5)
  // 资源重绑沿用导入器 ID，但原游戏的未保存参数不属于新游戏。
  const rebound = { ...gimi, gameId: 'new-game', gameName: '新登记游戏', options: { ...options, arguments: '--new-game' } }
  migoto.read.mockResolvedValueOnce({ ...snapshot, importers: [rebound, srmi] })
  await setValue(importer, gimi.id, 'change')
  await vi.waitFor(() => expect(args().value).toBe('--new-game'))
  expect(importer.selectedOptions[0]?.textContent?.trim()).toBe(rebound.gameName)
  expect(action(root, 'migoto.actions.save').disabled).toBe(true)
  expect(migoto.save).not.toHaveBeenCalled()
})
