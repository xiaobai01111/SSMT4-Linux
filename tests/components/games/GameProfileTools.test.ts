import { expect, test, vi } from 'vitest'
import { parse } from 'smol-toml'
import { defineComponent, nextTick } from 'vue'
import GameSettingsDialog from '../../../src/components/games/profile/GameSettingsDialog.vue'
import { parseProfile, profileDefaults } from '@/features/games/profile'
import { useGameProfile } from '@/composables/games/useGameProfile'
import { mountSurface } from '../support/mount'
import { button, enter, field, installStatus, notice, resource, saveProfileDraft, t } from './fixtures'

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
function attachFile(input: HTMLInputElement, content: string, format = 'json') {
  const files = new DataTransfer()
  files.items.add(new File([content], 'profile.' + format, { type: 'application/' + format }))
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

async function pendingSave() {
  // 模拟保存开始前已经发出的文件选择、输入法等异步操作，允许它们在回执前完成。
  let editor!: ReturnType<typeof useGameProfile>
  const receipt = vi.fn()
  const pending = Promise.withResolvers<Awaited<ReturnType<typeof saveProfileDraft>>>()
  const save = vi.fn(saveProfileDraft).mockReturnValueOnce(pending.promise)
  const original = { info: { displayName: 'Original', extension: 'info' }, extension: 'root' }
  const read = vi.fn(async () => ({ value: original }))
  const surface = defineComponent({ setup() {
    editor = useGameProfile(resource(), receipt)
    return () => null
  } })
  const importDraft = vi.fn(async (id: string, text: string) => ({ value: parseProfile(text, profileDefaults(id, 'Atlas')) }))
  await mountSurface(surface, { globals: { ssmt4Desktop: { gameProfiles: { read, save, importDraft } } } })
  await vi.waitFor(() => expect(editor.loading.value).toBe(false))
  editor.draft.value.info.displayName = 'Submitted'
  const saving = editor.save()
  // 扩展字段只在未经投影的基线里，不能被默认模型剔除后再送回宿主。
  const request = JSON.parse(save.mock.lastCall![1])
  expect(request.expected).toEqual(original)
  expect(request.draft.extension).toBeUndefined()
  expect(request.replace).toEqual([])
  return { editor, save, receipt, pending, saving, importDraft, submitted: request.draft }
}

test('未创建档案时只提交有编辑的草稿，首次基线明确为空', async () => {
  const read = vi.fn(async () => ({ value: null }))
  const save = vi.fn(saveProfileDraft)
  const { root } = await mountSurface(GameSettingsDialog, {
    props: { game: resource(), status: installStatus(), initialSection: 'info', readError: '', reading: false, refresh: vi.fn() },
    globals: { ssmt4Desktop: { gameProfiles: { read, save } } },
  })
  // 默认草稿不应仅因没有数据库记录就产生一次写入。
  const name = await vi.waitFor(() => field(root, 'game.info.displayName'))
  expect(button(root, 'game.settings.save').disabled).toBe(true)
  await enter(name, 'Created')
  button(root, 'game.settings.save').click()
  await vi.waitFor(() => expect(root.querySelector('.editor-sync')?.textContent).toBe(t('game.settings.synchronized')))
  const request = JSON.parse(save.mock.lastCall![1])
  expect(request).toMatchObject({ expected: null, draft: { info: { displayName: 'Created' } }, replace: [] })
  expect(request).not.toHaveProperty('defaults')
})

test('保存期间输入和分组重置保持待保存，下一次提交使用完整回执及明确替换范围', async () => {
  const { editor, save, pending, saving, importDraft, submitted } = await pendingSave()
  editor.draft.value.info.displayName = 'Still typing'
  editor.reset('runtime')
  editor.reset('runtime')
  const latest = { ...submitted, launch: { args: '--new', migotoEnabled: true }, extension: 'new' }
  pending.resolve({ value: { profile: latest, conflict: false } })
  await saving
  expect(editor.synchronized.value).toBe(false)
  // 重置组显示上仍是默认值，不能丢掉这次明确替换。其他组仍按宿主的实际回执更新。
  expect(editor.draft.value.launch.args).toBe('--new')
  expect(editor.draft.value.info.displayName).toBe('Still typing')
  await editor.save()
  const groupSave = JSON.parse(save.mock.lastCall![1])
  expect(groupSave).toMatchObject({ expected: latest, replace: ['runtime'] })
  expect(groupSave.draft).toMatchObject({ info: { displayName: 'Still typing' }, launch: { args: '--new', migotoEnabled: true } })
  expect(editor.synchronized.value).toBe(true)
  // 导入取代尚未提交的分组重置，仍要用户再次点击保存。
  editor.reset('launch')
  // 收到拒绝时保留原草稿，即使文件在浏览器内是可以解析的 JSON。
  const before = JSON.stringify(editor.draft.value)
  importDraft.mockRejectedValueOnce(new Error('unsupported extension'))
  await editor.importFile(new File(['{"launch":{"extension":true}}'], 'newer.json'))
  const retained = JSON.stringify(editor.draft.value)
  expect(retained).toBe(before)
  await editor.importFile(new File([importedProfile], 'draft.json'))
  expect(importDraft).toHaveBeenLastCalledWith('atlas', importedProfile)
  expect(save).toHaveBeenCalledTimes(2)
  await editor.save()
  const fullSave = JSON.parse(save.mock.lastCall![1])
  expect(fullSave.replace).toEqual(['all'])
})

test('已经打开的文件在保存过程中读完，回执不清空导入的替换范围', async () => {
  const { editor, save, pending, saving, submitted } = await pendingSave()
  // 导入完成时前一次提交仍在宿主排队，即使导入字段与提交值相同也保留该意图。
  const content = JSON.stringify(submitted)
  await editor.importFile(new File([content], 'same.json'))
  pending.resolve({ value: { profile: submitted, conflict: false } })
  await saving
  expect(editor.synchronized.value).toBe(false)
  await editor.save()
  const request = JSON.parse(save.mock.lastCall![1])
  expect(request.replace).toEqual(['all'])
})

test('请求期间新输入与回执更新了同一控件，保留草稿并拦截再次保存', async () => {
  const { editor, save, receipt, pending, saving, submitted } = await pendingSave()
  // 发出保存时两边均未改动启动参数，此后另一个窗口也提交了新的启动参数。
  editor.draft.value.launch.args = '--typing'
  const latest = { ...submitted, launch: { args: '--new' } }
  pending.resolve({ value: { profile: latest, conflict: false } })
  await saving
  expect(editor.draft.value.launch.args).toBe('--typing')
  expect(editor.saveConflict.value).toBe(true)
  expect(receipt).not.toHaveBeenCalled()
  await editor.save()
  expect(save).toHaveBeenCalledOnce()
})

test('保存冲突保留草稿和导出，只有明确重新加载成功后才能再保存', async () => {
  const latest = { info: { displayName: 'Updated Atlas' }, future: { revision: 8 } }
  const read = vi.fn().mockResolvedValueOnce({ value: { info: { displayName: 'Atlas' } } })
    .mockResolvedValueOnce({ error: 'READ_FAILED' }).mockResolvedValue({ value: latest })
  const save = vi.fn(saveProfileDraft).mockResolvedValueOnce({ value: { profile: latest, conflict: true } })
  const { root } = await mountSurface(GameSettingsDialog, {
    props: { game: resource(), status: installStatus(), initialSection: 'info', readError: '', reading: false, refresh: vi.fn() },
    globals: { ssmt4Desktop: { gameProfiles: { read, save } } },
  })
  const name = () => field(root, 'game.info.displayName')
  await vi.waitFor(() => expect(name().value).toBe('Atlas'))
  expect(button(root, 'game.settings.save').disabled).toBe(true)
  await enter(name(), 'My Atlas')
  button(root, 'game.settings.save').click()
  const warning = await notice(t('game.profile.conflict'))
  // 冲突时不能显示“游戏配置已保存”，也不能用回执覆盖当前草稿。
  expect(root.querySelector('.el-message')).toBeNull()
  expect(name().value).toBe('My Atlas')
  expect(button(root, 'game.settings.save').disabled).toBe(true)
  // 失败后的重复点击和复制操作不能隐式覆盖另一入口的提交。
  button(root, 'game.settings.save').click()
  const clipboard = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue(undefined)
  await tool(root, 'game.settings.copyProfile')
  const copied = parse(clipboard.mock.lastCall![0])
  expect(copied).toMatchObject({ info: { displayName: 'My Atlas' } })
  expect(save).toHaveBeenCalledOnce()
  button(warning, 'game.profile.reload').click()
  await notice(t('game.profile.desktopReadFailed'))
  expect(name().value).toBe('My Atlas')
  expect(button(root, 'game.settings.save').disabled).toBe(true)
  // 只有完整读取成功后才消除冲突。下一次保存携带新的原始记录。
  button(warning, 'game.profile.reload').click()
  await vi.waitFor(() => expect(name().value).toBe('Updated Atlas'))
  await enter(name(), 'New draft')
  button(root, 'game.settings.save').click()
  await vi.waitFor(() => expect(save).toHaveBeenCalledTimes(2))
  const next = JSON.parse(save.mock.lastCall![1])
  expect(next.expected).toEqual(latest)
})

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
  await tool(root, 'game.settings.importProfile')
  expect(input.accept).toContain('.toml')
  expect(input.accept).toContain('.json')
  // 先传入类型错误的 JSON，证明校验失败时原草稿没有被部分合并。
  expect(choose).toHaveBeenCalledOnce()
  attachFile(input, '{"info":{"displayName":42}}')
  await notice(t('game.profile.importFailed'))
  expect(field<HTMLInputElement>(root, 'game.info.displayName').value).toBe('My Unsaved Atlas')
  // 有效但不完整的配置由真实解析器补齐缺省字段。
  attachFile(input, '[info]\nconfigName = "atlas/custom"\ndisplayName = "Imported Atlas"\n[launch]\nargs = "-windowed"\n[runtime]\nmode = "native"', 'toml')
  await vi.waitFor(() => expect(field<HTMLInputElement>(root, 'game.info.displayName').value).toBe('Imported Atlas'))
  await tool(root, 'game.settings.copyProfile')
  await vi.waitFor(() => expect(clipboard).toHaveBeenCalledOnce())
  // 导出的是未落盘的多个分组，不是只复制当前页的显示字段。
  const copied = clipboard.mock.lastCall![0]
  const profile = parse(copied)
  expect(profile).toMatchObject({
    info: { displayName: 'Imported Atlas' }, launch: { args: '-windowed' }, runtime: { mode: 'native' },
  })

  // 捕获浏览器下载边界，验证文件名净化和导出内容与剪贴板完全一致。
  const objectUrl = vi.spyOn(URL, 'createObjectURL')
  const download = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
  await tool(root, 'game.settings.exportProfile')
  expect((download.mock.contexts[0] as HTMLAnchorElement | undefined)?.download).toBe('atlas_custom.toml')
  const blob = objectUrl.mock.lastCall?.[0]
  expect(blob?.type).toBe('application/toml')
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
