import { expect, onTestFinished, test, vi } from 'vitest'
import { nextTick } from 'vue'
import {
  atlas, button, element, enter, game, localMods, localReady,
  localRow as row, localRows, loose, mountMods, t, taskId, workspaceHost, zebra,
} from './workspace'

test('按作者搜索和按状态筛选，全部选中只作用于当前可管理条目', async () => {
  const { root } = await mountMods(workspaceHost())
  const panel = await localReady(root)
  // 状态优先模式下，名称靠前的禁用项仍排在所有启用项后。
  expect(localRows(panel)).toEqual([loose.name, zebra.name, atlas.name])
  const zebraRow = row(panel, zebra.name)
  expect(zebraRow.textContent).toContain(t('mods.remote.categories.shader'))
  expect(zebraRow.textContent).toContain(zebra.version)
  expect(zebraRow.textContent).toContain('2 KiB')
  expect(zebraRow.textContent).toContain(zebra.updatedAt)
  const looseRow = row(panel, loose.name)
  expect(looseRow.textContent).toContain(t('mods.local.looseIni'))
  expect(element<HTMLButtonElement>(looseRow, '[role=switch]').disabled).toBe(true)
  expect(button(looseRow, 'mods.local.actionUninstall').disabled).toBe(true)
  // 刻意搜索作者而非名称，并带空格与大写，验证搜索会标准化关键词。
  const search = element<HTMLInputElement>(panel, 'input[type="search"]')
  await enter(search, ' BLUE frame ')
  expect(localRows(panel)).toEqual([zebra.name])
  button(panel, 'mods.local.filter.disabled').click()
  await nextTick()
  expect(panel.textContent).toContain(t('mods.local.noMatches'))
  expect(panel.querySelector('.path-grid')).toBeNull()
  const selectAll = element<HTMLInputElement>(panel, `input[aria-label="${t('mods.local.selectAll')}"]`)
  expect(selectAll.disabled).toBe(true)

  // 清空搜索后才能看到状态筛选的结果；选中状态须与原生复选框保持一致。
  await enter(search, '')
  expect(localRows(panel)).toEqual([atlas.name])
  button(panel, 'mods.local.filter.all').click()
  await nextTick()
  // 全选后的散装 INI 仍不可管理，不应混入下一次批量操作。
  selectAll.click()
  await nextTick()
  const labels = [...panel.querySelectorAll('.mod-row input:checked')].map(control => control.getAttribute('aria-label'))
  expect(labels).toEqual([zebra.name, atlas.name])
  expect(element<HTMLInputElement>(row(panel, loose.name), 'input').disabled).toBe(true)
  element<HTMLInputElement>(row(panel, zebra.name), 'input').click()
  await nextTick()
  expect(selectAll.checked).toBe(false)
  // 全选不是简单切换标记；它必须随某一行取消选择而重算。
  selectAll.click()
  await nextTick()
  selectAll.click()
  await nextTick()
  expect(button(panel, 'mods.local.disableSelected').disabled).toBe(true)
})

test('启用和禁用单项后用宿主回执更新路径与状态', async () => {
  const host = workspaceHost()
  const { root } = await mountMods(host)
  const panel = await localReady(root)
  // 同一条目在两种状态下使用同一个稳定 ID，不需要从路径推测。
  const enabledAtlas = { ...atlas, enabled: true, relativePath: 'Mod/DX11/Mods/Atlas' }
  host.modManagement.mods.mockResolvedValueOnce([zebra, enabledAtlas, loose])
  element<HTMLButtonElement>(row(panel, atlas.name), '[role=switch]').click()
  await vi.waitFor(() => expect(host.modManagement.mods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'change', action: 'enable', ids: [atlas.id] }, 'dx11'))
  // 等操作结束后比较完整路径，确认目录和禁用后缀同时切换。
  await localReady(root)
  expect(element(row(panel, atlas.name), '.mod-path').textContent).toBe('Mod/DX11/Mods/Atlas')
  expect(element(row(panel, atlas.name), '[role=switch]').getAttribute('aria-checked')).toBe('true')
  expect(element(root, '[data-tone="loaded"] .stat-value').textContent).toBe('3')

  // 目录前缀由宿主回执决定，只有完成后才重新计算总览。
  host.modManagement.mods.mockResolvedValueOnce(localMods)
  element<HTMLButtonElement>(row(panel, atlas.name), '[role=switch]').click()
  await vi.waitFor(() => expect(host.modManagement.mods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'change', action: 'disable', ids: [atlas.id] }, 'dx11'))
  await localReady(root)
  expect(element(row(panel, atlas.name), '.mod-path').textContent).toBe('Mod/DX11/Mods/.Mods/Atlas.disable')
  expect(element(root, '[data-tone="disabled"] .stat-value').textContent).toBe('1')
})

test('挂载恢复默认过滤；批量启用仅提交当前可见条目', async () => {
  const key = 'ssmt4.mod-preferences.v1'
  // 本地面板先以缺省偏好挂载，再由父视图恢复保存的筛选。
  localStorage.setItem(key, JSON.stringify({ defaultFilter: 'disabled' }))
  onTestFinished(() => localStorage.removeItem(key))
  const host = workspaceHost()
  const { root } = await mountMods(host)
  const panel = await localReady(root)
  expect(localRows(panel)).toEqual([atlas.name])
  element<HTMLInputElement>(panel, `input[aria-label="${t('mods.local.selectAll')}"]`).click()
  await nextTick()
  // 启用后条目不再属于当前筛选；回执到达前不能误选隐藏的其他 Mod。
  host.modManagement.mods.mockResolvedValueOnce([zebra, { ...atlas, enabled: true, relativePath: 'Mod/DX11/Mods/Atlas' }, loose])
  button(panel, 'mods.local.enableSelected').click()
  await vi.waitFor(() => expect(host.modManagement.mods).toHaveBeenLastCalledWith(game.id, taskId, { kind: 'change', action: 'enable', ids: [atlas.id] }, 'dx11'))
  await vi.waitFor(() => expect(localRows(panel)).toEqual([]))
})
