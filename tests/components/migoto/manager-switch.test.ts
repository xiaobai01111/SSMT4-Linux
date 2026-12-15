import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import { action, at, field, setValue, snapshot, t, waves } from './fixtures'
import { checkedMode, managerLabels, openManager } from './managerPage'

// 只登记一款同时支持三个加载器的游戏，避免测试误用其他游戏的档案。
const game = { ...snapshot, importers: [waves] }

async function loaderToggle(page: ParentNode) {
  return vi.waitFor(() => at<HTMLInputElement>(page, '.game-heading input'))
}

// 同时覆盖跨 DX 版本和同一 DX 版本的不同加载器，强制版本也不应隐藏其他入口。
test.each([
  ['dx11', 'overtone', 'overtone', 'XXMI', 'Overtone'],
  ['overtone', 'xxmi', 'dx11', 'Overtone', 'XXMI'],
  ['wwmi-dx12', 'overtone', 'overtone', 'ReShade', 'Overtone'],
])('从 %s 切换到 %s 先确认，取消不写入，确认后只提交一次启用', async (from, section, target, oldName, nextName) => {
  const launch = { migotoEnabled: true, migotoMode: from, forceRenderer: true }
  const { page, save, migoto, loaderCheck, router } = await openManager(section, game, launch)
  const toggle = await loaderToggle(page)
  expect(managerLabels(page)).toEqual(['XXMI 管理', 'Overtone 管理', 'ReShade 管理'])
  expect(toggle.checked).toBe(false)
  expect(toggle.disabled).toBe(false)
  // 浏览候选加载器时展示该候选的依赖和声明路径，即使另一个模式仍在启用。
  const source = at(page, '.runtime-source')
  expect(source.textContent).toContain(`[${target}]`)
  expect(source.textContent).toContain('[[graphics.components]]')
  expect(source.querySelector('summary')?.textContent).toContain(target === 'overtone' ? 'dxvk · vkd3d' : 'dxvk')
  // 导入器详情也应指向本页开关，不能再要求先关闭原加载器。
  if (target === 'overtone') {
    at<HTMLButtonElement>(page, '.mode-button').click()
    const details = at(page, '.migoto-dialog[open]')
    expect(details.textContent).toContain('打开本页开关可切换加载器')
    expect(details.textContent).not.toContain(t('migoto.mode.changeHint'))
    expect(details.textContent).not.toContain(t('migoto.mode.save'))
    action(details, 'migoto.mode.back').click()
  }
  toggle.click()
  const dialog = await vi.waitFor(() => at(page, '.migoto-enable[open]'))
  // 提示必须说清从哪个加载器切换到哪个加载器，预检也必须针对目标模式。
  const message = at(dialog, '.switch-warning').textContent
  expect(message).toContain(waves.gameName)
  expect(message).toContain(oldName)
  expect(message).toContain(nextName)
  expect(message!.indexOf(oldName)).toBeLessThan(message!.indexOf(nextName))
  expect(message).toContain('是否继续')
  expect(checkedMode(loaderCheck.mock.lastCall![1])).toBe(target)
  expect(dialog.querySelector('.enable-picker input')).toBeNull()
  action(dialog, 'game.common.cancel').click()
  await nextTick()
  expect(save).not.toHaveBeenCalled()
  expect(launch.migotoMode).toBe(from)
  expect(toggle.checked).toBe(false)

  // 不能先关闭游戏开关，那会清理目标加载器的部署并使刚才的预检失效。
  toggle.click()
  const confirm = await vi.waitFor(() => action(page, 'migoto.manager.switch'))
  confirm.click()
  await vi.waitFor(() => expect(toggle.checked).toBe(true))
  expect(save).toHaveBeenCalledOnce()
  expect(save.mock.lastCall![0]).toBe(waves.gameId)
  // 并发检查需要启用前的真实基线，不能用预检时替换过模式的临时档案。
  const change = JSON.parse(save.mock.lastCall![1])
  expect(change.expected.launch).toMatchObject({ migotoEnabled: true, migotoMode: from, forceRenderer: true })
  expect(change.launch).toEqual({ migotoEnabled: true, migotoMode: target })
  expect(migoto.undeploy).not.toHaveBeenCalled()
  // 再次从普通入口进入，默认选中项应与已提交的启动档案一致。
  await router.push('/settings?section=mod-management&game=' + waves.gameId)
  await vi.waitFor(() => expect(at(page, '.manager-sidebar [aria-current="page"]').textContent).toContain(nextName))
})

test('启用前重新读取其他窗口的更改，目标依赖不满足时保留原加载器', async () => {
  const { page, read, save, loaderCheck, migoto } = await openManager('overtone', game)
  const toggle = await loaderToggle(page)
  // 进入页面后才开启的另一个加载器也必须出现在确认内容里。
  read.mockResolvedValueOnce({ value: { launch: { migotoEnabled: true, migotoMode: 'wwmi-dx12' } } })
  // 即使能够选择目标模式，依赖未就绪仍不能替换正在生效的选择。
  loaderCheck.mockResolvedValueOnce({ value: { ready: false, checks: [] } })
  toggle.click()
  const dialog = await vi.waitFor(() => at(page, '.migoto-enable[open]'))
  expect(at(dialog, '.switch-warning').textContent).toContain('ReShade')
  expect(checkedMode(loaderCheck.mock.lastCall![1])).toBe('overtone')
  expect(action(dialog, 'migoto.manager.switch').disabled).toBe(true)
  action(dialog, 'game.common.cancel').click()
  expect(toggle.checked).toBe(false)
  expect(save).not.toHaveBeenCalled()
  expect(migoto.undeploy).not.toHaveBeenCalled()
})

test('切换确认后档案冲突，采用宿主回执且不重新提交', async () => {
  const { page, save, migoto } = await openManager('xxmi', game, { migotoEnabled: true, migotoMode: 'overtone' })
  const toggle = await loaderToggle(page)
  toggle.click()
  const confirm = await vi.waitFor(() => action(page, 'migoto.manager.switch'))
  // 在点击确认之前，另一窗口把启动加载器从 Overtone 改成了 ReShade。
  save.mockResolvedValueOnce({ value: { profile: { launch: { migotoEnabled: true, migotoMode: 'wwmi-dx12' } }, conflict: true } })
  confirm.click()
  await vi.waitFor(() => expect(at(page, '.game-heading').textContent).toContain('ReShade'))
  expect(toggle.checked).toBe(false)
  expect(save).toHaveBeenCalledOnce()
  expect(migoto.undeploy).not.toHaveBeenCalled()
})

test('未启用其他加载器时允许直接启用本页，注入方式独立应用', async () => {
  const { page, migoto, save, loaderCheck } = await openManager('xxmi', game, { migotoEnabled: false, migotoMode: 'overtone' })
  const toggle = await loaderToggle(page)
  // XXMI 的基础配置和组件位于同一页。未保存的修改阻止用旧配置预检。
  await setValue(field(page, 'migoto.injection.method'), 'direct', 'change')
  expect(toggle.disabled).toBe(true)
  migoto.save.mockResolvedValueOnce({ ...snapshot, importers: [{ ...waves, options: { ...waves.options, injection: 'direct' } }] })
  action(page, 'migoto.actions.save').click()
  await vi.waitFor(() => expect(toggle.disabled).toBe(false))
  expect(save).not.toHaveBeenCalled()
  toggle.click()
  const confirm = await vi.waitFor(() => action(page, 'migoto.mode.enable'))
  expect(page.querySelector('.switch-warning')).toBeNull()
  expect(checkedMode(loaderCheck.mock.lastCall![1])).toBe('dx11')
  confirm.click()
  await vi.waitFor(() => expect(toggle.checked).toBe(true))
  // 保存关闭状态下的加载器选择时，无须额外写入普通启动的渲染器设置。
  const change = JSON.parse(save.mock.lastCall![1])
  expect(change.launch).toEqual({ migotoEnabled: true, migotoMode: 'dx11' })
})

test('旧档案未分配时可以直接选择默认加载器，无须启用或固定渲染版本', async () => {
  const { page, save } = await openManager('xxmi', game, { migotoEnabled: false })
  const toggle = await loaderToggle(page)
  const assign = await vi.waitFor(() => at<HTMLButtonElement>(page, '.game-heading button.text-action'))
  expect(toggle.checked).toBe(false)
  expect(save).not.toHaveBeenCalled()
  assign.click()
  // 仅更新模式，不能顺手打开加载器或改动当前环境。
  await vi.waitFor(() => expect(save).toHaveBeenCalledOnce())
  const patch = JSON.parse(save.mock.lastCall![1])
  expect(patch.launch).toEqual({ migotoMode: 'dx11' })
  await vi.waitFor(() => expect(page.querySelector('.game-heading button.text-action')).toBeNull())
  expect(toggle.checked).toBe(false)
})
