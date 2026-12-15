import { expect, onTestFinished, test, vi } from 'vitest'
import { h, nextTick, reactive, ref } from 'vue'
import GameLaunchSettings from '@/components/games/profile/GameLaunchSettings.vue'
import type { DownloadJob, GameInstallStatus, LauncherInstallerDownloadJob, ProtonReply } from '@/desktop/bridge'
import { launchDefaults, type GameLaunch } from '@/features/games/launch'
import { profileDefaults } from '@/features/games/profile'
import { runtimeDefaults } from '@/features/games/runtime'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'
import { button, enter, field, guidedGame, importedDirectory, notice, t } from './fixtures'
import { downloadsHost, launcherInstallerJob } from '../operations/downloads'
import { mountSurface } from '../support/mount'

function requiredElement<T extends Element = HTMLElement>(root: ParentNode, selector: string) {
  // 找不到会交互的控件时报告选择器，而不是让后续操作抛空引用。
  const node = root.querySelector<T>(selector)
  if (!node) throw new Error(`Missing launch element: ${selector}`)
  return node
}

function openPreview(root: ParentNode) {
  // 命令预览嵌套在游戏选项里；先打开外层，再点击预览自己的标题。
  requiredElement(root, '.editor-section:has(#launch-command-preview-title) > summary').click()
  const summary = requiredElement(root, 'summary:has(#launch-command-preview-title)')
  summary.click()
  return summary.closest('details')!
}

async function mountLaunch(draft: Partial<GameLaunch>, target: {
  gameId: string, installation?: GameInstallStatus['installed'], imported?: GameInstallStatus['imported'],
} = { gameId: 'game' }) {
  // 保留完整的初始启动配置，验证预览与下载不会顺带分配或启用加载器。
  const launch = ref({ ...launchDefaults(), ...draft })
  const runtime = runtimeDefaults()
  // 用共享桌面挂载清理进度通知，同时保留父级接收的真实草稿。
  const { root, pinia } = await mountSurface(() => h(GameLaunchSettings, {
    ...target, runtime, info: profileDefaults(target.gameId, 'Atlas').info, synchronized: true, modelValue: launch.value,
    'onUpdate:modelValue': (value: GameLaunch) => { launch.value = value },
  }))
  return { root, launch, pinia }
}

test('插入占位符保留引号和光标；移除重名变量不误删剩余值', async () => {
  const { root, launch } = await mountLaunch({ args: 'mangohud -windowed', env: [
    { key: 'LANG', value: 'C' }, { key: 'LANG', value: 'zh_CN.UTF-8' },
  ] })
  const args = field<HTMLInputElement>(root, 'game.launch.args')
  const tokens = requiredElement<HTMLDetailsElement>(root, 'details')
  tokens.open = true
  const command = button(tokens, '%command%')
  // 从未聚焦的文本框没有用户选区，第一次插入应该追加独立参数而不是拼到词尾。
  command.click()
  await nextTick()
  expect(args.value).toBe('mangohud -windowed %command%')

  // 只替换引号内的选区；后面的参数和两侧引号均应原样保留。
  await enter(args, 'env "old" -windowed')
  args.setSelectionRange(5, 8)
  button(tokens, '${PREFIX}').click()
  await nextTick()
  expect(args.value).toBe('env "${PREFIX}" -windowed')
  expect(launch.value.args).toBe(args.value)
  expect(args.selectionStart).toBe(14)
  expect(args.selectionEnd).toBe(14)

  // 两个环境变量同名时，只按用户点击的行删除，仍可修正另一行。
  requiredElement<HTMLButtonElement>(root, 'button[aria-label="移除变量 1"]').click()
  await nextTick()
  expect(requiredElement<HTMLInputElement>(root, 'input[placeholder="VALUE"]').value).toBe('zh_CN.UTF-8')
  expect(launch.value.env).toEqual([{ key: 'LANG', value: 'zh_CN.UTF-8' }])
})

test('桌面命令预览忽略较晚抵达的旧草稿回执', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  const old = Promise.withResolvers<{ value: { command: string } }>()
  const preview = vi.fn().mockReturnValueOnce(old.promise).mockResolvedValueOnce({ value: { command: '/games/run --new' } })
  // 目录解析与命令预览走不同的桥接调用，路径回执不决定预览文本。
  const paths = vi.fn().mockResolvedValue({ value: { executable: '/games/run', cwd: '/games' } })
  vi.stubGlobal('ssmt4Desktop', { gameProfiles: { preview, paths } })
  const { root } = await mountLaunch({ executable: '/games/run', args: '--old' })
  const output = () => requiredElement(root, 'output').textContent?.trim()
  // 打开输出所在的折叠面板后才判断用户能读到的预览状态。
  openPreview(root)

  // 第一次请求已经发出才编辑，确保测试的不是防抖取消，而是在途回执换序。
  await vi.advanceTimersByTimeAsync(200)
  expect(preview).toHaveBeenCalledTimes(1)
  expect(output()).toBe('正在解析启动命令…')
  await enter(field<HTMLInputElement>(root, 'game.launch.args'), '--new')
  await vi.advanceTimersByTimeAsync(200)
  expect(output()).toBe('/games/run --new')

  // 旧回执在新命令已经可见后才完成，最终输出不能回退。
  old.resolve({ value: { command: '/games/run --old' } })
  await old.promise
  await nextTick()
  expect(output()).toBe('/games/run --new')
})

test('无法核验导入时停止预览，状态恢复后才重新显示当前命令', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  const old = Promise.withResolvers<{ value: { command: string } }>()
  const preview = vi.fn().mockReturnValueOnce(old.promise).mockResolvedValueOnce({ value: { command: '/games/current' } })
  const paths = vi.fn().mockResolvedValue({ value: { executable: '/games/current', cwd: '/games' } })
  vi.stubGlobal('ssmt4Desktop', { gameProfiles: { preview, paths } })
  const target = reactive<{ gameId: string, imported: NonNullable<GameInstallStatus['imported']> }>({
    gameId: 'atlas', imported: importedDirectory,
  })
  const { root } = await mountLaunch({ executable: '/old/manual' }, target)
  const details = openPreview(root)
  await vi.advanceTimersByTimeAsync(200)

  // 让绑定在旧请求仍运行时失效，避免只覆盖预览尚未提交的情况。
  target.imported = { ...importedDirectory, state: 'unknown' }
  await nextTick()
  old.resolve({ value: { command: '/old/stale' } })
  await vi.advanceTimersByTimeAsync(200)
  expect(details.textContent).toContain(t('game.import.unknownHint'))
  expect(details.querySelector('output')).toBeNull()
  expect(preview).toHaveBeenCalledTimes(1)
  expect(paths).toHaveBeenCalledTimes(1)

  // 同一个绑定恢复可核验后，应发出新请求而不是重新使用迟到的旧结果。
  target.imported = importedDirectory
  await nextTick()
  await vi.advanceTimersByTimeAsync(200)
  expect(details.textContent).not.toContain(t('game.import.unknownHint'))
  expect(details.querySelector('output')?.textContent).toContain('/games/current')
})

test('已就绪快照之后发生的宿主拒绝仍翻译错误并保留诊断编号', async () => {
  // 初始登记仍为就绪；正文权限故障只在实际的宿主预览中出现。
  vi.stubGlobal('ssmt4Desktop', { gameProfiles: {
    paths: async () => ({ value: { executable: '/games/run', cwd: '/games' } }),
    preview: async () => ({ error: 'native permission error', errorCode: 'GAME_IMPORT_ACCESS_DENIED', operationId: 'cafe-1-2' }),
  } })
  const { root } = await mountLaunch({}, { gameId: 'atlas', imported: importedDirectory })
  expect(openPreview(root).open).toBe(true)
  const alert = await notice(t('game.import.accessDeniedHint'))
  expect(alert.textContent).toContain('cafe-1-2')
  expect(alert.textContent).not.toContain('native permission error')
})

const { installation: guidedInstall } = guidedGame
const { prefixLauncher } = guidedInstall

test('已上线的安装回执决定启动器指南、自动路径和手选程序', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  // 自定义路径含空格和花括号，界面和宿主都必须得到原文。
  const prefix = '/custom/{Prefix} & resources'
  const managedExecutable = `${guidedInstall.prefix}/drive_c/${prefixLauncher.path}`
  const cwd = `${prefix}/pfx/drive_c/Program Files/Orbit Desk`
  const executable = `${prefix}/pfx/drive_c/${prefixLauncher.path}`
  const manualCwd = `${prefix}/pfx/drive_c/Tools/Orbit`
  const manualExecutable = `${manualCwd}/DeskStart.exe`
  // 宿主可按现存的 drive_c 或 pfx 布局解析；受管前缀与手动前缀故意使用不同布局。
  const paths = vi.fn()
    .mockResolvedValueOnce({ value: { executable: managedExecutable, cwd: managedExecutable.slice(0, managedExecutable.lastIndexOf('/')) } })
    .mockResolvedValueOnce({ value: { executable, cwd } })
    .mockResolvedValueOnce({ value: { executable: manualExecutable, cwd: manualCwd } })
  const preview = vi.fn().mockResolvedValue({ value: { command: '' } })
  const chooseGamePath = vi.fn().mockResolvedValue({ status: 'selected', path: manualExecutable })
  const migoto = { read: vi.fn().mockResolvedValue({ importers: [{ gameId: guidedGame.gameId, taskId: guidedInstall.jobId }] }) }
  vi.stubGlobal('ssmt4Desktop', { chooseGamePath, gameProfiles: { paths, preview }, modManagement: migoto })
  const { root, launch } = await mountLaunch({}, guidedGame)
  const guide = requiredElement(root, '.launcher-guide')
  expect(guide.querySelector('h3')?.textContent).toBe(`官方启动器 · ${prefixLauncher.name}`)
  // 指南显示安装回执路径，以及配置中相对于两种 Prefix 布局的入口。
  expect([...guide.querySelectorAll('dd')].map(path => path.textContent)).toEqual([guidedInstall.prefix, guidedInstall.gameDir])
  expect([...guide.querySelectorAll('ol bdi')].map(path => path.textContent)).toEqual([
    `drive_c/${prefixLauncher.path}`, `pfx/drive_c/${prefixLauncher.path}`,
  ])
  const programInput = field<HTMLInputElement>(root, 'game.launch.executable')
  const cwdInput = field<HTMLInputElement>(root, 'game.launch.cwd')
  expect(programInput.placeholder).toBe(t('game.launch.prefixLauncher.autoExecutable'))
  expect(programInput.value).toBe('')
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.launch.prefixLauncher.migoto')))
  expect(requiredElement(root, '.loader-settings').getAttribute('href')).toBe('/settings?section=mod-management&game=' + guidedGame.gameId)

  // 先等待已登记目录的缺省值，不能把自动路径当作用户选中的程序保存。
  await vi.advanceTimersByTimeAsync(200)
  expect(programInput.value).toBe(managedExecutable)
  expect(launch.value).toEqual(launchDefaults())

  await enter(field<HTMLInputElement>(root, 'game.prefix.customPath'), prefix)
  expect([...guide.querySelectorAll('dd')].map(path => path.textContent)).toEqual([prefix, guidedInstall.gameDir])
  await vi.advanceTimersByTimeAsync(200)
  const automaticRequest = JSON.stringify({ launch: { executable: '', prefix }, runtime: { mode: 'proton' } })
  expect(paths).toHaveBeenNthCalledWith(2, guidedGame.gameId, automaticRequest)
  expect(programInput.value).toBe(executable)
  expect(cwdInput.value).toBe(cwd)
  expect(launch.value).toEqual({ ...launchDefaults(), prefix })

  // 原生选取回执必须刷新工作目录，并且只保存选中的程序，不保存其派生目录。
  requiredElement(root, '.path-controls:has(input[id="' + programInput.id + '"]) button').click()
  await vi.advanceTimersByTimeAsync(200)
  expect(chooseGamePath).toHaveBeenCalledWith('file')
  const manualRequest = JSON.stringify({ launch: { executable: manualExecutable, prefix }, runtime: { mode: 'proton' } })
  expect(paths).toHaveBeenNthCalledWith(3, guidedGame.gameId, manualRequest)
  expect(programInput.value).toBe(manualExecutable)
  expect(cwdInput.value).toBe(manualCwd)
  expect(launch.value).toEqual({ ...launchDefaults(), prefix, executable: manualExecutable })
})

test('正文无法核验时 C: 回执仍能独立预览，且不丢弃未使用的草稿', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  // 即使旧状态仍带启动器描述，C: 收据也只显示并运行已签收的主程序。
  const installation = { ...guidedInstall, entryInPrefix: true as const }
  const cwd = `${installation.prefix}/drive_c/Program Files/Fixture`
  const executable = `${cwd}/Game.exe`
  const paths = vi.fn().mockResolvedValue({ value: { executable, cwd } })
  const preview = vi.fn().mockResolvedValue({ value: { command: executable } })
  vi.stubGlobal('ssmt4Desktop', { chooseGamePath: vi.fn(), gameProfiles: { paths, preview } })
  // 暂不使用的草稿不应被清空，切回普通安装后仍可使用。
  const draft = { executable: '/old/custom.exe', prefix: '/old/prefix' }
  const imported = { ...importedDirectory, jobId: installation.jobId, associated: true, state: 'unknown' } as const
  const { root, launch } = await mountLaunch(draft, { gameId: guidedGame.gameId, installation, imported })
  const program = field<HTMLInputElement>(root, 'game.launch.executable')
  await vi.advanceTimersByTimeAsync(200)
  expect(program.value).toBe(executable)
  expect(root.querySelector('#launch-command-preview')?.textContent).toContain(executable)
  expect(program.readOnly).toBe(true)
  expect(root.querySelector('.launcher-guide')).toBeNull()
  expect(field<HTMLInputElement>(root, 'game.prefix.managedPath').value).toBe(installation.prefix)
  expect(button(root, 'game.prefix.rebuild').disabled).toBe(true)
  expect(launch.value).toEqual({ ...launchDefaults(), ...draft })
})

// 各种不可用的关联不能借用依然在线的启动器或已经存在的导入器。
test.each([
  { name: '无关联', imported: null, hint: 'game.launch.publisherBodyRequired' },
  { name: '旧关联无入口', imported: { entry: '' }, hint: 'game.launch.publisherBodyRequired' },
  { name: '不同任务', imported: { jobId: importedDirectory.jobId }, hint: 'game.launch.publisherBodyRequired' },
  { name: '独立导入', imported: { associated: false }, hint: 'game.launch.publisherBodyRequired' },
  { name: '正文离线', imported: { state: 'offline' }, hint: 'game.import.offlineHint' },
  { name: '正文替换', imported: { state: 'changed' }, hint: 'game.import.changedHint' },
  { name: '入口缺失', imported: { state: 'missingEntry' }, hint: 'game.import.missingEntryHint' },
  { name: '权限被拒绝', imported: { state: 'accessDenied' }, hint: 'game.import.accessDeniedHint' },
  { name: '状态未知', imported: { state: 'unknown' }, hint: 'game.import.unknownHint' },
  { name: '启动器离线', imported: {}, online: false, hint: 'game.launch.migotoUnavailable' },
  { name: '同任务可用入口', imported: {}, hint: 'game.launch.prefixLauncher.migoto' },
] as const)('C: 启动表单沿用启动器和关联状态提示，只能前往设置管理加载器（$name）', async (row) => {
  const installation = { ...guidedInstall, entryInPrefix: true as const, online: 'online' in row ? row.online : true }
  const imported = row.imported && { ...importedDirectory, jobId: installation.jobId, associated: true, ...row.imported }
  const migoto = { read: vi.fn().mockResolvedValue({ importers: [{ gameId: guidedGame.gameId, taskId: installation.jobId }] }) }
  vi.stubGlobal('ssmt4Desktop', { modManagement: migoto })
  const { root } = await mountLaunch({}, { gameId: guidedGame.gameId, installation, imported })
  await vi.waitFor(() => expect(root.textContent).toContain(t(row.hint)))
  expect(root.querySelector('input[aria-describedby][type="checkbox"]')).toBeNull()
  expect(requiredElement(root, '.loader-settings').getAttribute('href')).toBe('/settings?section=mod-management&game=' + guidedGame.gameId)
})

test('外部源离线时不显示自动入口，仍可打开独立的私有 Prefix', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  const imported = { ...importedDirectory, state: 'offline' } as const
  // 正文和 Prefix 分属不同目录，离线不会阻止管理留在宿主的数据。
  const paths = vi.fn()
  const prefix = vi.fn().mockResolvedValue({ value: { path: imported.prefix } })
  const preview = vi.fn().mockResolvedValue({ error: 'OFFLINE' })
  vi.stubGlobal('ssmt4Desktop', { gameProfiles: { paths, prefix, preview } })
  const { root } = await mountLaunch({}, { gameId: 'atlas', imported })
  await vi.advanceTimersByTimeAsync(200)
  expect(paths).not.toHaveBeenCalled()
  expect(preview).not.toHaveBeenCalled()
  expect(field<HTMLInputElement>(root, 'game.launch.executable').value).toBe('')
  expect(field<HTMLInputElement>(root, 'game.prefix.managedPath').value).toBe(imported.prefix)
  const open = button(root, 'game.prefix.open')
  expect(open.disabled).toBe(false)
  open.click()
  expect(prefix).toHaveBeenCalledExactlyOnceWith('open-prefix', 'atlas', imported.prefix)
})

// 旧回执没有配置且在线状态可变；两种情况都不能从游戏 ID 或渠道猜测。
test.each([
  { ...guidedGame, installation: { ...guidedInstall, prefixLauncher: undefined } },
  { ...guidedGame, installation: { ...guidedInstall, prefixLauncher: null } },
  { ...guidedGame, installation: { ...guidedInstall, online: false } },
  { ...guidedGame, installation: null },
])('没有在线启动器配置时保留普通入口：%j', async (target) => {
  const { root } = await mountLaunch({}, target)
  expect(root.querySelector('.launcher-guide')).toBeNull()
  expect(field<HTMLInputElement>(root, 'game.launch.executable').placeholder).toBe(t('game.launch.managedExecutable'))
})

test('网页预览保留启动器指南，但不能下载或跳转外部网站', async () => {
  const { root } = await mountLaunch({}, guidedGame)
  const guide = requiredElement(root, '.launcher-guide')
  expect(guide.textContent).toContain(t('download.desktopOnly'))
  expect(button(guide, 'game.launch.prefixLauncher.download').disabled).toBe(true)
  expect(guide.querySelector('a')).toBeNull()
})

test('下载按钮只提交游戏及当前安装任务，等待宿主返回', async () => {
  const downloadJob = launcherInstallerJob('909', 'queued')
  const pending = Promise.withResolvers<ProtonReply<LauncherInstallerDownloadJob>>()
  const active: DownloadJob[] = []
  const { bridge } = downloadsHost(active)
  const enqueueLauncherInstaller = vi.fn(() => pending.promise)
  vi.stubGlobal('ssmt4Desktop', { downloads: { ...bridge, enqueueLauncherInstaller } })
  const { root, pinia, launch } = await mountLaunch({}, guidedGame)
  const jobs = useVersionJobsStore(pinia)
  jobs.restore()
  onTestFinished(() => jobs.stop())
  const download = button(root, 'game.launch.prefixLauncher.download')
  download.click()
  await nextTick()
  expect(download.disabled).toBe(true)
  // 发布项网址只属于资源元数据，不能和安装号一起提交给下载桥。
  expect(enqueueLauncherInstaller).toHaveBeenCalledExactlyOnceWith(guidedGame.gameId, guidedInstall.jobId)
  // 排队应答到达前，不能把假定的文件路径显示成可用安装器。
  expect(root.querySelector('.launcher-guide [role="status"]')).toBeNull()
  active.push(downloadJob)
  pending.resolve({ value: downloadJob })
  await vi.waitFor(() => expect(download.disabled).toBe(false))
  const receipt = requiredElement(root, '.launcher-guide [role="status"]')
  expect(receipt.querySelector('bdi')?.textContent).toBe(downloadJob.destinationPath)
  expect(receipt.textContent).toContain(t('game.launch.prefixLauncher.downloadProgress'))
  // 下载中心与设置页必须看到同一条宿主任务，不能在设置页维护另一份进度。
  expect(jobs.active).toContainEqual(downloadJob)
  expect(launch.value).toEqual(launchDefaults())
})
