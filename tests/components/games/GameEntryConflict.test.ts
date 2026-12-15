import { expect, test, vi } from 'vitest'
import { h, nextTick, shallowRef } from 'vue'
import GameSettingsDialog from '@/components/games/profile/GameSettingsDialog.vue'
import MigotoCheckReport from '@/components/games/MigotoCheckReport.vue'
import { profileDefaults } from '@/features/games/profile'
import { mountSurface } from '../support/mount'
import { button, enter, field, importedDirectory, installStatus, notice, resource, saveProfileDraft, t } from './fixtures'

// 保留带空格、非 ASCII 字符和多级相对路径的外部目录，避免只比较文件名。
const game = resource()
const body = importedDirectory
const registered = `${body.root}/${body.entry}`
const custom = `${body.root}/Launcher.exe`

async function editor(existing = false) {
  const profile = profileDefaults(game.id, game.name)
  Object.assign(profile.launch, { executable: custom, args: '-windowed', prefix: '/custom/prefix', migotoEnabled: true })
  // 旧任务已解除后，启动档案仍按游戏 ID 读取。绑定的成功回执不携带新的任务信息。
  const status = shallowRef(installStatus({ imported: existing ? body : null, importChannels: [body.channel] }))
  // 宿主在同一事务更新已有自定义路径。界面必须等回执后从档案回读实际结果。
  const bind = vi.fn(async (_id: string, root: string, _channel: string, entry: string) => {
    if (entry) profile.launch.executable = `${root}/${entry}`
    return { value: { ok: true } }
  })
  const chooseGamePath = vi.fn().mockResolvedValue({ status: 'selected', path: body.root })
  const save = vi.fn(saveProfileDraft)
  // 路径助手只返回展示值，不会替用户提交草稿。
  const paths = vi.fn(async (_id: string, json: string) => {
    const { launch } = JSON.parse(json)
    return { value: { executable: launch.executable || registered, cwd: body.root } }
  })
  const read = vi.fn().mockImplementation(async () => ({ value: profile }))
  const gameProfiles = { read, save, paths, preview: async () => ({ value: { command: '' } }) }
  const refresh = vi.fn(async () => {
    // 模拟宿主在绑定后按渠道补上省略的入口，更正时则使用显式相对路径。
    const request = bind.mock.lastCall
    if (request) status.value = installStatus({ imported: { ...body, entry: request[3] || body.entry } })
  })
  const { root } = await mountSurface(() => h(GameSettingsDialog, {
    game, status: status.value, initialSection: 'install', readError: '', reading: false, refresh,
  }), { globals: { ssmt4Desktop: { gameProfiles, downloads: { bindGameDirectory: bind }, chooseGamePath } } })
  return { root, profile, bind, read, save }
}

test('重新导入后展示残留的自定义主程序，恢复自动只改草稿，显式保存保留其他配置', async () => {
  const { root, profile, bind, save } = await editor()
  expect(root.querySelector('.entry-conflict')).toBeNull()
  button(root, 'game.import.chooseFolder').click()
  const submit = await vi.waitFor(() => button(root, 'game.import.bind'))
  submit.click()
  const restore = await vi.waitFor(() => button(root, 'game.import.useAutoEntry'))
  // 不能把遗留的绝对路径传给本次导入，即使它也在本体目录中。
  expect(bind).toHaveBeenCalledExactlyOnceWith(game.id, body.root, body.channel, '')
  expect(root.querySelector('.entry-conflict')?.textContent).toContain(custom)
  expect(root.querySelector('.entry-conflict')?.textContent).toContain(registered)
  expect(save).not.toHaveBeenCalled()
  restore.click()
  // 只切到可核对和保存的配置页；推导的绝对路径不能反写到配置中。
  await vi.waitFor(() => expect(field(root, 'game.launch.executable').value).toBe(registered))
  expect(root.querySelector('.editor-sync')?.textContent).toBe(t('game.settings.unsaved'))
  expect(save).not.toHaveBeenCalled()
  button(root, 'game.settings.save').click()
  // 核对完整保存载荷，防止恢复路径时连带重置参数、Prefix 或模组开关。
  await vi.waitFor(() => expect(root.querySelector('.editor-sync')?.textContent).toBe(t('game.settings.synchronized')))
  const { draft: saved } = JSON.parse(save.mock.lastCall![1])
  expect(saved).toEqual({ ...profile, launch: { ...profile.launch, executable: '' } })
  expect(bind).toHaveBeenCalledOnce()
})

function section(root: ParentNode, key: string) {
  // 侧栏标签前带章节号，只匹配翻译后的栏目名。
  const tab = [...root.querySelectorAll<HTMLButtonElement>('.editor-rail nav button')]
    .find(item => item.textContent?.endsWith(t(key)))
  tab!.click()
}

test.each([
  [false, body.entry],
  [true, body.entry],
  [true, 'Other/New.exe'],
] as const)('手填入口同步自定义主程序，保留其他未保存编辑，已有登记 %s，路径 %s', async (existing, entry) => {
  const { root, profile, bind, save } = await editor(existing)
  // 先修改其他字段，验证回读不会清空草稿或把它当成已保存的内容。
  section(root, 'game.settings.launchTab')
  await vi.waitFor(() => expect(field(root, 'game.launch.executable').value).toBe(custom))
  await enter(field(root, 'game.launch.args'), '--unsaved')
  section(root, 'game.settings.installTab')
  if (existing) await vi.waitFor(() => button(root, 'game.import.useAutoEntry'))
  const choose = await vi.waitFor(() => button(root, existing ? 'game.import.correctEntry' : 'game.import.chooseFolder'))
  choose.click()
  const submit = await vi.waitFor(() => button(root, existing ? 'game.import.saveEntry' : 'game.import.bind'))
  await enter(field(submit.form!, 'game.import.entry'), entry)
  expect(submit.disabled).toBe(false)
  submit.click()
  await vi.waitFor(() => expect(root.querySelector('.binding-form')).toBeNull())
  expect(bind).toHaveBeenCalledExactlyOnceWith(game.id, body.root, body.channel, entry)
  expect(root.querySelector('.entry-conflict')).toBeNull()
  expect(save).not.toHaveBeenCalled()
  section(root, 'game.settings.launchTab')
  await vi.waitFor(() => expect(field(root, 'game.launch.executable').value).toBe(`${body.root}/${entry}`))
  expect(field(root, 'game.launch.args').value).toBe('--unsaved')
  expect(root.querySelector('.editor-sync')?.textContent).toBe(t('game.settings.unsaved'))
  button(root, 'game.settings.save').click()
  await vi.waitFor(() => expect(save).toHaveBeenCalledOnce())
  // 检查真实保存输入，避免仅修正展示值，下次保存又恢复旧主程序。
  const { expected, draft: saved } = JSON.parse(save.mock.lastCall![1])
  expect(expected).toEqual(profile)
  expect(saved).toEqual({ ...profile, launch: { ...profile.launch, args: '--unsaved' } })
})

test('登记成功后回读失败，重试只刷新主程序，保留参数草稿', async () => {
  const { root, bind, read, save } = await editor(true)
  section(root, 'game.settings.launchTab')
  await vi.waitFor(() => expect(field(root, 'game.launch.executable').value).toBe(custom))
  await enter(field(root, 'game.launch.args'), '--pending')
  section(root, 'game.settings.installTab')
  await vi.waitFor(() => button(root, 'game.import.useAutoEntry'))
  button(root, 'game.import.correctEntry').click()
  // 模拟业务提交后短暂失去配置连接，旧草稿此时不能再写入。
  read.mockResolvedValueOnce({ error: 'unavailable' })
  const submit = await vi.waitFor(() => button(root, 'game.import.saveEntry'))
  submit.click()
  await vi.waitFor(() => expect(root.querySelector('.binding-form')).toBeNull())
  section(root, 'game.settings.launchTab')
  const error = await notice(t('game.profile.desktopReadFailed'))
  expect(root.querySelector('.editor-footer .btn-primary')).toBeNull()
  // 重试只读回档案，不能再次更正登记，或把整个档案覆盖到草稿。
  button(error, 'game.common.retry').click()
  await vi.waitFor(() => expect(field(root, 'game.launch.executable').value).toBe(registered))
  expect(field(root, 'game.launch.args').value).toBe('--pending')
  expect(bind).toHaveBeenCalledOnce()
  expect(save).not.toHaveBeenCalled()
})

test('从配置页取消恢复不写入配置', async () => {
  const { root, bind, save } = await editor(true)
  await vi.waitFor(() => button(root, 'game.import.useAutoEntry'))
  section(root, 'game.settings.launchTab')
  await nextTick()
  const restore = await vi.waitFor(() => button(root, 'game.import.useAutoEntry'))
  restore.click()
  await nextTick()
  button(root, 'game.common.cancel').click()
  await vi.waitFor(() => expect(root.querySelector('dialog')!.open).toBe(false))
  expect(save).not.toHaveBeenCalled()
  expect(bind).not.toHaveBeenCalled()
})

test('依赖报告给出两条路径和配置入口，不能从只读预检修改启动档案', async () => {
  // 结构化信息优先于宿主原文，切换语言时不依赖中文错误匹配。
  const item = { id: 'target', status: 'missing', detail: '原始诊断', entryConflict: { registered, custom } }
  const { root } = await mountSurface(MigotoCheckReport, { props: {
    available: true, pending: false, failure: '', result: { ready: false, checks: [item] },
  } })
  expect(root.textContent).toContain(custom)
  expect(root.textContent).toContain(registered)
  expect(root.textContent).toContain(t('game.import.entryCheckHint'))
  expect(root.textContent).not.toContain(item.detail)
  expect(root.querySelector('button')).toBeNull()
})
