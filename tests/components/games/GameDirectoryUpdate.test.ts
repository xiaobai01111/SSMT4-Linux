import { expect, test, vi } from 'vitest'
import { h } from 'vue'
import GameInstallSettings from '../../../src/components/games/install/GameInstallSettings.vue'
import { useGameInstallStatus } from '../../../src/composables/games/useGameInstallStatus'
import type { GameDirectoryImport, GameDirectoryUpdate, GameDirectoryUpdatePage } from '../../../src/desktop/bridge'
import { defaults } from '../../../src/desktop/preferences'
import { usePreferencesStore } from '../../../src/stores/preferences'
import { translate } from '../../../src/shared/translate.ts'
import { mountSurface } from '../support/mount'
import { button, enter, field, importedDirectory, installStatus, notice, t } from './fixtures'

// 唯一令牌跨快照不变，只有新的检查才应换令牌。
const gameId = 'atlas', { jobId, channel } = importedDirectory, token = 'ab'.repeat(16)
const attempt = { token, quality: 'high', version: '9.8.7', phase: 'ready', downloadBytes: 2048, added: 100, replaced: 1 } satisfies GameDirectoryUpdate
const high = { channel, quality: 'high', version: attempt.version }
const options = { folder: 'Atlas', revision: 'test', releases: [high, { ...high, quality: '' }, { ...high, channel: 'other', quality: 'other' }], default: high }
const largeFile = 'Data/大型 {资源}.pak'
const scan = { stage: 'scanning', completed: 2, total: 12, currentFile: largeFile, fileBytes: 1024, fileSize: 16384 } as const

function mountInstall(downloads: Record<string, unknown>) {
  // 使用生产状态查询和真实 DOM 控件，只隔离主进程；用例不会打开游戏文件。
  return mountSurface({ setup() {
    const { status, reading, readError, refresh } = useGameInstallStatus(() => gameId)
    return () => h(GameInstallSettings, { gameId, status: status.value, reading: reading.value, readError: readError.value, refresh })
  } }, { globals: { ssmt4Desktop: { downloads } } })
}

// 让跨页的替换项跟首屏的缺失文件不同，能抓住错误的页偏移或还在展示旧结果的问题。
function page(offset: number): GameDirectoryUpdatePage {
  return { total: 101, items: offset === 0
    ? Array.from({ length: 100 }, (_, i) => ({ path: `Data/新增 ${i}.pak`, kind: 'add' }))
    : [{ path: 'Data/替换文件.pak', kind: 'replace' }] }
}

async function mountPolledUpdate(initial: GameDirectoryUpdate) {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  let externalUpdate = initial
  const gameStatus = vi.fn(async () => ({ value: installStatus({ imported: importedDirectory, options, externalUpdate }) }))
  const surface = await mountInstall({ gameStatus, gameDirectoryUpdateFiles: async () => ({ value: page(0) }) })
  // 推进生产轮询的时钟，不在每次取样时点击刷新；这样才能捕获停止轮询或重复读。
  await vi.advanceTimersByTimeAsync(0)
  gameStatus.mockClear()
  return { ...surface, gameStatus, async poll(patch: Partial<GameDirectoryUpdate>) {
    externalUpdate = { ...externalUpdate, ...patch }
    await vi.advanceTimersByTimeAsync(1000)
  } }
}

function bar(root: ParentNode, key: string, locale = 'zh-CN') {
  const label = translate(locale, `game.update.progress.${key}`)
  return [...root.querySelectorAll('progress')].find(item => item.getAttribute('aria-label') === label)
}

test('扫描只展示宿主样本，大文件读取无需等待文件数变化', async () => {
  const { root, poll, gameStatus } = await mountPolledUpdate({ ...attempt, phase: 'checking', version: '' })
  // 旧宿主没有进度；尚无总量也不能把原生进度条误设为 0/1。
  expect(root.textContent).toContain(t('game.update.checking'))
  expect(root.querySelector('progress')).toBeNull()
  await poll({ progress: { stage: 'scanning', completed: 0 } as GameDirectoryUpdate['progress'] })
  expect(root.textContent).toContain(t('game.update.progress.scanning'))
  expect(root.querySelector('progress')).toBeNull()
  await poll({ progress: { stage: 'scanning', completed: 0, total: 0 } })
  expect(root.querySelector('progress')).toBeNull()

  await poll({ progress: scan })
  expect(bar(root, 'scanning')).toMatchObject({ value: 2, max: 12 })
  expect(bar(root, 'currentFile')?.getAttribute('aria-valuetext')).toBe('1 KiB / 16 KiB')
  expect(root.textContent).toContain(largeFile)
  await poll({ progress: { ...scan, fileBytes: 8192 } })
  expect(bar(root, 'scanning')).toMatchObject({ value: 2, max: 12 })
  expect(bar(root, 'currentFile')).toMatchObject({ value: 8192, max: 16384 })
  expect(root.textContent).toContain('8 KiB / 16 KiB')
  // 自动播报只跟随阶段，不随文件字节数变化。
  expect([...root.querySelectorAll('[role="status"]')].map(item => item.textContent).join(' ')).not.toContain('8 KiB')
  expect(gameStatus).toHaveBeenCalledTimes(4)
})

test('换令牌清空旧扫描，冻结计划移除进度并停止轮询', async () => {
  const { root, poll, gameStatus } = await mountPolledUpdate({ ...attempt, phase: 'checking', version: '', progress: scan })
  expect(root.textContent).toContain(largeFile)
  // 另一个窗口发起的新令牌可以还没有任何采样。
  await poll({ token: 'cd'.repeat(16), progress: undefined })
  expect(root.querySelector('progress')).toBeNull()
  expect(root.textContent).not.toContain(largeFile)
  // 终态不显示遗留采样，仍提供真正的文件列表。
  await poll({ phase: 'ready', version: attempt.version, progress: scan })
  expect(root.textContent).not.toContain('Data/新增 0.pak')
  button(root, 'game.update.viewResult').click()
  await vi.advanceTimersByTimeAsync(0)
  expect(root.querySelector('dialog[open]')?.textContent).toContain('Data/新增 0.pak')
  expect(root.querySelector('progress')).toBeNull()
  // 文件清单走独立的分页接口，打开它不应恢复已结束的状态轮询。
  await vi.advanceTimersByTimeAsync(3000)
  expect(gameStatus).toHaveBeenCalledTimes(2)
})

test('应用时逐阶段显示字节、写入文件、最终校验和中断状态', async () => {
  const { root, pinia, poll } = await mountPolledUpdate({ ...attempt, phase: 'applying', progress: { ...scan, stage: 'rechecking' } })
  expect(bar(root, 'rechecking')).toMatchObject({ value: 2, max: 12 })
  expect(bar(root, 'currentFile')).toMatchObject({ value: 1024, max: 16384 })
  // 下载量与估算分开，不能以已完成文件数显示网络进度。
  await poll({ progress: { stage: 'downloading', completed: 4096, total: 8192 } })
  expect(bar(root, 'downloading')?.getAttribute('aria-valuetext')).toBe('4 KiB / 8 KiB')
  expect(bar(root, 'rechecking')).toBeUndefined()
  const writing = { stage: 'writing', completed: 0, total: 1, currentFile: largeFile } as const
  await poll({ progress: writing })
  expect(bar(root, 'writing')?.getAttribute('aria-valuetext')).toBe(t('game.update.progress.files', { done: 0, total: 1 }))
  expect(root.textContent).toContain(largeFile)
  expect(bar(root, 'currentFile')).toBeUndefined()
  await poll({ progress: { ...writing, completed: 1 } })
  expect(bar(root, 'writing')).toMatchObject({ value: 1, max: 1 })
  const verifying = { ...scan, stage: 'verifying' } as const
  await poll({ progress: verifying })
  expect(bar(root, 'verifying')).toMatchObject({ value: 2, max: 12 })
  expect(bar(root, 'currentFile')).toMatchObject({ value: 1024, max: 16384 })

  // 不等下一次游戏状态查询，偏好切换也会为同一样本重新翻译标签。
  vi.stubGlobal('ssmt4Preferences', { set: async () => ({ ...defaults, language: 'en' }) })
  await usePreferencesStore(pinia).update(['language', 'en'])
  expect(bar(root, 'verifying', 'en')?.getAttribute('aria-valuetext')).toBe('Files completed: 2 / 12')
  expect(root.textContent).not.toContain(t('game.update.progress.verifying'))
  await poll({ phase: 'interrupted' })
  expect(root.textContent).toContain(translate('en', 'game.update.interrupted'))
  expect(root.querySelector('progress')).toBeNull()
  expect(root.textContent).not.toContain(largeFile)
})

test('绑定渠道内明确选择画质，分页核对冻结计划，宿主拒绝写入不算完成', async () => {
  let externalUpdate: GameDirectoryUpdate | null = null
  // 状态读独立于命令回执，模拟尚未完成的后台检查。
  const gameStatus = async () => ({ value: installStatus({ imported: importedDirectory, options, externalUpdate }) })
  const check = vi.fn(async () => {
    externalUpdate = { ...attempt, phase: 'checking', version: '', added: 0, replaced: 0, downloadBytes: 0 }
    return { value: { ok: true } }
  })
  const files = vi.fn(async (_game: string, _job: string, _token: string, offset: number) => ({ value: page(offset) }))
  const apply = vi.fn(async () => ({ error: '冻结后原文件已有变化' }))
  const { root } = await mountInstall({ gameStatus, checkGameDirectoryUpdate: check, gameDirectoryUpdateFiles: files, applyGameDirectoryUpdate: apply })
  await vi.waitFor(() => expect(button(root, 'game.update.check').disabled).toBe(true))
  const quality = field<HTMLSelectElement>(root, 'game.release.quality')
  expect([...quality.options].map(row => row.textContent)).not.toContain('other')
  // 即使首装默认高画质，也必须先显式选择；正在检查时不显示尚未冻结的目标版本。
  await enter(quality, 'high')
  button(root, 'game.update.check').click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.update.checking')))
  expect(check).toHaveBeenCalledExactlyOnceWith(gameId, jobId, 'high')
  expect(quality.value).toBe('high')
  expect(root.textContent).not.toContain(t('game.update.targetVersion'))
  expect(apply).not.toHaveBeenCalled()

  // 只在打开弹窗后读取宿主清单，不让文件路径铺在安装页面。
  externalUpdate = attempt
  button(root, 'game.install.refreshStatus').click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.update.ready')))
  const result = root.querySelector('dialog')!
  expect(result.open).toBe(false)
  expect(files).not.toHaveBeenCalled()
  const view = button(root, 'game.update.viewResult')
  view.click()
  await vi.waitFor(() => expect(result.textContent).toContain('Data/新增 0.pak'))
  expect(result.open).toBe(true)
  expect(result.textContent).toContain('2 KiB')
  expect(result.textContent).toContain(attempt.version)
  // 下一页只读一份新快照，不累积隐藏列表。
  button(result, 'game.update.nextPage').click()
  await vi.waitFor(() => expect(result.textContent).toContain('Data/替换文件.pak'))
  expect(result.textContent).not.toContain('Data/新增 0.pak')
  expect(files).toHaveBeenNthCalledWith(2, gameId, jobId, token, 100)
  button(result, 'game.update.review').click()
  await vi.waitFor(() => expect(result.textContent).toContain(t('game.update.overwriteWarning')))
  // 即使已经看到了覆盖警告，关窗也不能代替明确授权。
  button(result, 'game.common.close').click()
  expect(result.open).toBe(false)
  expect(apply).not.toHaveBeenCalled()
  // 重开保留清单页码，但上次未提交的覆盖确认不继承。
  view.click()
  await vi.waitFor(() => expect(result.textContent).toContain('Data/替换文件.pak'))
  expect(result.textContent).not.toContain(t('game.update.overwriteWarning'))
  button(result, 'game.update.review').click()
  await vi.waitFor(() => expect(button(result, 'game.update.confirm').disabled).toBe(false))
  button(result, 'game.update.confirm').click()
  await notice('冻结后原文件已有变化')
  // 预像复核被拒后保留原结果，用户仍能回看清单。
  expect(result.open).toBe(true)
  expect(apply).toHaveBeenCalledExactlyOnceWith(gameId, jobId, token)
  expect(root.textContent).not.toContain(t('game.update.complete'))
})

test('重开后已中断计划可在来源缺失时显式继续，不自动检查或写入', async () => {
  let externalUpdate: GameDirectoryUpdate = { ...attempt, phase: 'interrupted', added: 0 }
  const gameStatus = async () => ({ value: installStatus({ imported: importedDirectory, externalUpdate }) })
  // 没有可选来源时照样能查看宿主保存的冻结清单。
  const files = async () => ({ value: { items: page(100).items, total: 1 } })
  const apply = vi.fn(async () => {
    externalUpdate = { ...externalUpdate, phase: 'applying' }
    return { value: { ok: true } }
  })
  const { root } = await mountInstall({ gameStatus, gameDirectoryUpdateFiles: files, applyGameDirectoryUpdate: apply })
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.update.interrupted')))
  button(root, 'game.update.viewResult').click()
  const result = root.querySelector('dialog')!
  await vi.waitFor(() => expect(button(result, 'game.update.resume').disabled).toBe(false))
  expect(apply).not.toHaveBeenCalled()
  expect(root.textContent).not.toContain(t('game.update.check'))
  button(result, 'game.update.resume').click()
  await vi.waitFor(() => expect(button(result, 'game.update.confirm').disabled).toBe(false))
  button(result, 'game.update.confirm').click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.update.applying')))
  // 应用开始后让出弹窗，才能看到安装页上的实时进度。
  expect(result.open).toBe(false)
  // 受理后仍不能以缓存字节、目标版本或离线计数推测校验成功。
  expect(root.textContent).not.toContain(t('game.update.complete'))
  expect(apply).toHaveBeenCalledExactlyOnceWith(gameId, jobId, token)
  externalUpdate = { ...externalUpdate, phase: 'complete' }
  window.dispatchEvent(new Event('focus'))
  await notice(t('game.update.complete'))
})

test('无法核验时关闭旧的更新确认，恢复访问后仍须重新确认', async () => {
  let imported: GameDirectoryImport = importedDirectory
  const gameStatus = async () => ({ value: installStatus({ imported, options, externalUpdate: attempt }) })
  const files = async () => ({ value: page(0) }), apply = vi.fn()
  const { root } = await mountInstall({ gameStatus, gameDirectoryUpdateFiles: files, applyGameDirectoryUpdate: apply })
  const view = await vi.waitFor(() => button(root, 'game.update.viewResult'))
  view.click()
  const result = root.querySelector('dialog')!
  await vi.waitFor(() => expect(button(result, 'game.update.review').disabled).toBe(false))
  button(result, 'game.update.review').click()
  await vi.waitFor(() => expect(button(result, 'game.update.confirm').disabled).toBe(false))

  // 已冻结的计划可见不等于确认仍有效，目录未知时必须撤销打开中的提交界面。
  imported = { ...imported, state: 'unknown' }
  window.dispatchEvent(new Event('focus'))
  await vi.waitFor(() => expect(result.open).toBe(false))
  expect(root.textContent).not.toContain(t('game.update.check'))
  view.click()
  await vi.waitFor(() => expect(result.textContent).toContain(t('game.update.blocked')))
  expect(result.textContent).not.toContain(t('game.update.confirm'))
  expect(result.textContent).not.toContain(t('game.update.review'))

  imported = importedDirectory
  window.dispatchEvent(new Event('focus'))
  await vi.waitFor(() => expect(result.open).toBe(false))
  view.click()
  await vi.waitFor(() => expect(button(result, 'game.update.review').disabled).toBe(false))
  expect(result.textContent).not.toContain(t('game.update.confirm'))
  expect(apply).not.toHaveBeenCalled()
})

test('从更新结果读取权限故障时显示翻译和原诊断编号', async () => {
  const externalUpdate = { ...attempt, phase: 'failed', error: 'native I/O failure [诊断 cafe-1-2]',
    errorCode: 'GAME_IMPORT_ACCESS_DENIED' } satisfies GameDirectoryUpdate
  const gameStatus = async () => ({ value: installStatus({ imported: { ...importedDirectory, state: 'accessDenied' }, externalUpdate }) })
  const { root } = await mountInstall({ gameStatus })
  const view = await vi.waitFor(() => button(root, 'game.update.viewResult'))
  view.click()
  const result = root.querySelector('dialog[open]')!
  expect(result.textContent).toContain(t('game.import.accessDeniedHint'))
  expect(result.textContent).toContain('cafe-1-2')
  expect(result.textContent).not.toContain('native I/O failure')
})

test('完成的文件清单可反复打开，关闭不会清掉结果或发起更新', async () => {
  const externalUpdate = { ...attempt, phase: 'complete' } satisfies GameDirectoryUpdate
  const gameStatus = async () => ({ value: installStatus({ imported: importedDirectory, options, externalUpdate }) })
  const files = vi.fn(async () => ({ value: page(0) })), apply = vi.fn()
  const { root } = await mountInstall({ gameStatus, gameDirectoryUpdateFiles: files, applyGameDirectoryUpdate: apply })
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.update.complete')))
  const result = root.querySelector('dialog')!, view = button(root, 'game.update.viewResult')
  // 读到完成回执不抢焦点，也不预读可能很长的文件清单。
  expect(result.open).toBe(false)
  expect(root.textContent).not.toContain('Data/新增 0.pak')
  expect(files).not.toHaveBeenCalled()
  // 已成功的结果仍能读到实际变更，但不再提供写入操作。
  for (let i = 0; i < 2; i++) {
    view.click()
    await vi.waitFor(() => expect(result.textContent).toContain('Data/新增 0.pak'))
    expect(result.open).toBe(true)
    expect(result.textContent).toContain(t('game.update.completedCounts', attempt))
    expect(result.textContent).not.toContain(t('game.update.review'))
    button(result, 'game.common.close').click()
    // 等路径卸下，避免下一次断言只命中上一轮残留的清单。
    await vi.waitFor(() => expect(root.textContent).not.toContain('Data/新增 0.pak'))
    expect(result.open).toBe(false)
  }
  expect(apply).not.toHaveBeenCalled()
})

// 目标已吻合不需要任何写操作，不能让用户额外确认一次空计划。
test('零差异直接展示目标已核实，不要求确认或申请文件页', async () => {
  const gameStatus = async () => ({ value: installStatus({ imported: importedDirectory,
    externalUpdate: { ...attempt, phase: 'complete', downloadBytes: 0, added: 0, replaced: 0, progress: scan } }) })
  const apply = vi.fn(), files = vi.fn()
  const { root } = await mountInstall({ gameStatus, gameDirectoryUpdateFiles: files, applyGameDirectoryUpdate: apply })
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.update.complete')))
  button(root, 'game.update.viewResult').click()
  const result = root.querySelector('dialog')!
  expect(result.open).toBe(true)
  expect(result.textContent).toContain(t('game.update.noChanges'))
  // 最终快照可能带旧扫描样本，但结果不能重新显示为进行中。
  expect(root.querySelector('progress')).toBeNull()
  expect(root.textContent).not.toContain(largeFile)
  expect(root.textContent).toContain(attempt.version)
  expect(root.textContent).not.toContain(t('game.update.review'))
  expect(apply).not.toHaveBeenCalled()
  expect(files).not.toHaveBeenCalled()
})
