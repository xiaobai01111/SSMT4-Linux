import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import GameSettingsDialog from '../../../src/components/games/profile/GameSettingsDialog.vue'
import { mountSurface } from '../support/mount'
import { button, enter, field, installStatus, notice, resource, t } from './fixtures'

const importedProfile = '{"info":{"configName":"atlas/custom","displayName":"Imported Atlas"},"launch":{"args":"-windowed"},"runtime":{"mode":"native"}}'

// 导航通过真实按钮切换页面，同时检查选中状态会随内容更新。
async function section(root: HTMLElement, key: string) {
  const tab = [...root.querySelectorAll<HTMLButtonElement>('nav button')].find(el => el.textContent?.endsWith(t(key)))
  expect(tab, t(key)).toBeDefined()
  tab!.click()
  await nextTick()
  expect(tab!.getAttribute('aria-current')).toBe('page')
}

// 桌面选取文件之前，浏览器输入控件收到同样的 FileList 与 change。
function attachFile(input: HTMLInputElement, content: string) {
  const files = new DataTransfer()
  files.items.add(new File([content], 'profile.json', { type: 'application/json' }))
  input.files = files.files
  input.dispatchEvent(new Event('change', { bubbles: true }))
}

// 恢复操作会卸载菜单；只检查仍挂载的菜单，不能用已脱离 DOM 的 open 状态判断。
async function tool(root: HTMLElement, key: string) {
  const tools = root.querySelector<HTMLDetailsElement>('.editor-tools')!
  tools.querySelector('summary')!.click()
  expect(tools.open).toBe(true)
  button(tools, key).click()
  await nextTick()
  expect(root.querySelector('.editor-tools[open]')).toBeNull()
}

test('导入失败不覆盖草稿；复制和导出保留未保存的完整配置', async () => {
  const clipboard = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue(undefined)
  const { root } = await mountSurface(GameSettingsDialog, {
    props: { game: resource(), status: installStatus(), initialSection: 'info',
      readError: '', reading: false, refresh: vi.fn() },
  })
  const input = root.querySelector<HTMLInputElement>('input[type="file"]')!
  await enter(field(root, 'game.info.displayName'), 'My Unsaved Atlas')
  // 先通过实际工具按钮触发系统选择；再用 FileList 模拟浏览器交回的文件。
  const choose = vi.spyOn(input, 'click')
  await tool(root, 'game.settings.importJson')
  // 先传入类型错误的 JSON，证明校验失败时原草稿没有被部分合并。
  expect(choose).toHaveBeenCalledOnce()
  attachFile(input, '{"info":{"displayName":42}}')
  await notice(t('game.profile.importFailed'))
  expect(field<HTMLInputElement>(root, 'game.info.displayName').value).toBe('My Unsaved Atlas')
  // 有效但不完整的配置由真实解析器补齐缺省字段。
  attachFile(input, importedProfile)
  await vi.waitFor(() => expect(field<HTMLInputElement>(root, 'game.info.displayName').value).toBe('Imported Atlas'))
  await tool(root, 'game.settings.copyProfile')
  await vi.waitFor(() => expect(clipboard).toHaveBeenCalledOnce())
  // 导出的是未落盘的多个分组，不是只复制当前页的显示字段。
  const copied = clipboard.mock.lastCall![0]
  const profile = JSON.parse(copied)
  expect(profile).toMatchObject({
    info: { displayName: 'Imported Atlas' }, launch: { args: '-windowed' }, runtime: { mode: 'native' },
  })

  // 捕获浏览器下载边界，验证文件名净化和导出内容与剪贴板完全一致。
  const objectUrl = vi.spyOn(URL, 'createObjectURL')
  const download = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
  await tool(root, 'game.settings.exportJson')
  expect((download.mock.contexts[0] as HTMLAnchorElement | undefined)?.download).toBe('atlas_custom.json')
  const blob = objectUrl.mock.lastCall?.[0]
  expect(await blob?.text()).toBe(copied)
})

test('分组恢复保留其他编辑，确认全部恢复才清空所有草稿', async () => {
  const refresh = vi.fn()
  const closed = vi.fn()
  const { root } = await mountSurface(GameSettingsDialog, {
    props: { game: resource(), status: installStatus(), initialSection: 'info', readError: '', reading: false, refresh, onClosed: closed },
  })
  attachFile(root.querySelector('input[type="file"]')!, importedProfile)
  await vi.waitFor(() => expect(field<HTMLInputElement>(root, 'game.info.displayName').value).toBe('Imported Atlas'))
  // 先验证取消完全无效，再验证分组恢复没有覆盖启动和运行环境。
  await tool(root, 'game.settings.resetSection')
  expect(root.textContent).toContain(t('game.settings.resetSectionQuestion'))
  button(root, 'game.common.cancel').click()
  await nextTick()
  expect(field<HTMLInputElement>(root, 'game.info.displayName').value).toBe('Imported Atlas')
  await tool(root, 'game.settings.resetSection')
  expect(root.querySelector('.reset-prompt')?.textContent).toContain(t('game.settings.resetSectionQuestion'))
  button(root, 'game.settings.confirmReset').click()
  await nextTick()
  expect(field<HTMLInputElement>(root, 'game.info.displayName').value).toBe('Atlas')
  // 其他分类仍应保留各自导入值，而不是跟随信息页恢复。
  await section(root, 'game.settings.launchTab')
  expect(field<HTMLInputElement>(root, 'game.launch.args').value).toBe('-windowed')
  await section(root, 'game.settings.runtimeTab')
  expect(field<HTMLSelectElement>(root, 'game.runtime.mode').value).toBe('native')

  // 切换分类取消待确认的恢复；安装页不会把配置误保存到宿主。
  await tool(root, 'game.settings.resetAll')
  await section(root, 'game.settings.installTab')
  expect(root.textContent).toContain(t('game.settings.installHint'))
  expect(root.querySelector('.editor-tools')).toBeNull()
  expect(refresh).toHaveBeenCalledWith('atlas')
  await section(root, 'game.settings.runtimeTab')
  expect(root.querySelector('.reset-prompt')).toBeNull()
  // 恢复全部后，曾由导入覆盖的启动与运行环境字段必须回到各自的缺省值。
  await tool(root, 'game.settings.resetAll')
  expect(root.textContent).toContain(t('game.settings.resetAllQuestion'))
  button(root, 'game.settings.confirmReset').click()
  await nextTick()
  expect(field<HTMLSelectElement>(root, 'game.runtime.mode').value).toBe('proton')
  await section(root, 'game.settings.launchTab')
  expect(field<HTMLInputElement>(root, 'game.launch.args').value).toBe('')
  button(root, 'game.common.cancel').click()
  expect(closed).toHaveBeenCalledOnce()
})
