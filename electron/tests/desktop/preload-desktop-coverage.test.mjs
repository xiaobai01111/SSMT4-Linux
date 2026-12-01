import assert from 'node:assert/strict'
import { test } from 'node:test'
import preload from '../fixtures/coverage-preload.cjs'

const load = () => preload.loadPreload(new URL('../../preload.cjs', import.meta.url))

test('下载中心保留分页、清表和安装确认的动作边界', async () => {
  // 保留安装任务的原始文本 ID，确认项须与冻结的任务一一对应。
  const { ssmt4Desktop: { downloads: d } } = load()
  const game = 'wwmi', task = '9007199254740993', version = 'v1.0.0'
  const cursor = { at: '1730000000000', id: task }
  // 不省略清表的多余参数；主进程要拒绝被误当作全量清理的筛选请求。
  // 分页游标作为一个对象原样传递，首页则不携带占位参数。
  const taskDetails = d.get(task)
  const commands = [
    [d.enqueue('proton', version), ['enqueue', 'proton', version]],
    [d.enqueueMigoto('importer', version), ['enqueueMigoto', 'importer', version]],
    [d.enqueueRemoteMod(game, task, 'nexus', 4, 9, 'Sky'), ['enqueueRemoteMod', game, task, 'nexus', 4, 9, 'Sky']],
    [d.gameStatus(game), ['gameStatus', game]],
    [d.enqueueGame(game, 'stable', 'hd'), ['enqueueGame', game, 'stable', 'hd']],
    [d.bindGameDirectory(game, '/媒体盘/游戏', 'stable', ''), ['bindGameDirectory', game, '/媒体盘/游戏', 'stable', '']],
    [d.forgetGameDirectory(game, task, '/意外参数'), ['forgetGameDirectory', game, task, '/意外参数']],
    [d.checkGameDirectoryUpdate(game, task, ''), ['checkGameDirectoryUpdate', game, task, '']],
    [d.applyGameDirectoryUpdate(game, task, version, '/恶意路径'), ['applyGameDirectoryUpdate', game, task, version, '/恶意路径']],
    [d.gameDirectoryUpdateFiles(game, task, version, 100), ['gameDirectoryUpdateFiles', game, task, version, 100]],
    [d.enqueueLauncherInstaller(game, task), ['enqueueLauncherInstaller', game, task]],
    [d.previewRules(game, task), ['previewRules', game, task]],
    [d.applyRules(game, task, 'revision'), ['applyRules', game, task, 'revision']],
    [d.restoreRules(game, task), ['restoreRules', game, task]],
    [d.verifyGame(game, task), ['verifyGame', game, task]],
    [d.uninstallGame(game, task), ['uninstallGame', game, task]],
    [d.installerDetails(task), ['installerDetails', task]],
    [d.confirmInstaller(task, 'runtime-key'), ['confirmInstaller', task, 'runtime-key']],
    [d.list('history'), ['list', 'history']],
    [d.list('history', cursor), ['list', 'history', cursor]],
    [d.clearHistory({ kind: 'game' }), ['clearHistory', { kind: 'game' }]],
    [d.clearHistory(), ['clearHistory']],
    [taskDetails, ['get', task]],
    [d.pause(task), ['pause', task]],
    [d.resume(task), ['resume', task]],
    [d.cancel(task), ['cancel', task]],
  ]
  for (const [reply, args] of commands) assert.deepEqual(await reply, { channel: 'ssmt4:downloads', args })
})

test('缓存预览和确认仍通过各自受限动作', async () => {
  // 清理令牌和分页游标独立，不能把任一值转换成文件路径。
  const { ssmt4Desktop: { cache } } = load()
  const token = 'clean-preview-2', page = { cursor: 'page-2' }
  const policy = { threshold: '56104960' }
  // 扫描与清理使用不同状态；清理编号不能被当成普通目录成员编号。
  const commands = [
    [cache.scan(), ['cacheScan']],
    [cache.status(), ['cacheStatus']],
    [cache.summary(), ['cacheSummary']],
    [cache.page(page), ['cachePage', page]],
    [cache.members('group-1', page), ['cacheMembers', 'group-1', page]],
    [cache.policy(), ['cachePolicy']],
    [cache.savePolicy(policy), ['cacheSavePolicy', policy]],
    [cache.cleanSafe(), ['cacheCleanSafe']],
    [cache.cleanStatus(), ['cacheCleanStatus']],
    [cache.cleanPage(page), ['cacheCleanPage', page]],
    [cache.preview('group-1'), ['cachePreview', 'group-1']],
    [cache.previewAdd(token, 'group-2'), ['cachePreviewAdd', token, 'group-2']],
    [cache.cleanConfirm(token, '/path/to/reject'), ['cacheCleanConfirm', token, '/path/to/reject']],
    [cache.autoStatus(), ['cacheAutoStatus']],
  ]
  for (const [reply, args] of commands) assert.deepEqual(await reply, { channel: 'ssmt4:cache', args })
})

test('系统设置、资源和窗口动作按各自的 IPC 方式交付', async () => {
  // 游戏图像按角色读取，不应与资源登记表共享参数。
  const { ssmt4Desktop: d, sent } = load()
  const url = 'https://example.org/docs', limits = { activeTasks: 2, globalBytesPerSecond: '9007199254740993' }
  // 下次启动使用的限额走独立通道，保存不等同于控制当前下载任务。
  // 只有窗口退出不需要等待回执，读取系统设置仍走请求通道。
  const savedConfig = d.downloadConfig.read()
  const requests = [
    [d.systemInfo(), 'system-info', []],
    [d.systemDependencies(), 'system-dependencies', []],
    [d.homeGames(['wwmi']), 'home-games', [['wwmi']]],
    [d.gameResources.list(), 'game-resources', []],
    [d.gameResources.artwork('wwmi', 'icon'), 'game-resources', ['wwmi', 'icon']],
    [d.openWebLink(url), 'open-web-link', [url]],
    [d.autostart(true), 'autostart', [true]],
    [d.storage('choose', 'data'), 'storage', ['choose', 'data']],
    [d.resourceCheck('apply', 'official'), 'resource-check', ['apply', 'official']],
    [d.versionCheck('check'), 'version-check', ['check']],
    [savedConfig, 'download-config', []],
    [d.downloadConfig.save(limits), 'download-config', [limits]],
  ]
  for (const [reply, channel, args] of requests) assert.deepEqual(await reply, { channel: 'ssmt4:' + channel, args })
  assert.equal(await d.systemDependencies('arbitrary-target'), null)
  // 退出是单向消息，界面无需为已关闭的窗口等待 IPC 回执。
  d.quit()
  assert.deepEqual(sent, [['ssmt4:quit']])
})

test('仅普通开发窗口暴露独立的引导读写桥', async () => {
  const entry = new URL('../../preload.cjs', import.meta.url)
  const { ssmt4Desktop: normal } = load()
  const { ssmt4Desktop: recovery } = preload.loadPreload(entry, ['--ssmt4-desktop-dev', '--ssmt4-metadata-recovery'])
  for (const desktop of [normal, recovery]) {
    assert.equal(desktop.onboarding, undefined)
    assert.equal(desktop.completeOnboarding, undefined)
  }
  // 完成是无参数写入，调用方传入路径时不能当作合法请求。
  const { ssmt4Desktop } = preload.loadPreload(entry, ['--ssmt4-desktop-dev'])
  assert.deepEqual(await ssmt4Desktop.onboarding(), { channel: 'ssmt4:onboarding', args: [] })
  assert.equal(await ssmt4Desktop.completeOnboarding('/arbitrary/database'), null)
  assert.deepEqual(await ssmt4Desktop.completeOnboarding(), { channel: 'ssmt4:onboarding-complete', args: [] })
})

test('恢复窗口只获得恢复与退出桥，正常窗口区分浏览器检查和封存', async () => {
  // 仓库有常规和受限两条预加载入口，先断言受限入口的完整公开面。
  const entry = new URL('../../preload.cjs', import.meta.url)
  const restricted = preload.loadPreload(entry, ['--ssmt4-metadata-recovery'])
  assert.deepEqual(Object.keys(restricted.ssmt4Desktop).sort(), ['metadata', 'quit', 'recovery'])
  assert.equal(restricted.ssmt4Desktop.recovery, true)
  for (const bridge of ['ssmt4BrowserStorage', 'ssmt4Logging', 'ssmt4Preferences', 'ssmt4Diagnostics']) {
    assert.equal(restricted[bridge], undefined)
  }
  const { metadata } = restricted.ssmt4Desktop
  // 历史分页保持文本游标，恢复动作不得透传额外路径或原生指令。
  const selected = { reportId: 'report', items: [{ id: 'project', action: 'accept' }] }
  const reportId = 'a'.repeat(64)
  for (const [request, args] of [
    [metadata.status(), ['status']],
    [metadata.check(), ['check']],
    [metadata.plan(selected), ['plan', selected]],
    [metadata.rebuild(reportId), ['rebuild', reportId]],
    [metadata.cancel(), ['cancel']],
    [metadata.history(), ['history']],
    [metadata.history('9007199254740993'), ['history', '9007199254740993']],
    [metadata.restart(), ['restart']],
  ]) assert.deepEqual(await request, { channel: 'ssmt4:metadata', args })

  const { ssmt4BrowserStorage: browser, renderer } = preload.loadPreload(entry)
  // 取消订阅应移除包装后的原监听，回调不读取 Electron 事件对象。
  const phases = []
  const unsubscribe = browser.onClose(phase => phases.push(phase))
  renderer.emit('ssmt4:browser-storage:close', { sender: 'private' }, 'check')
  renderer.emit('ssmt4:browser-storage:close', { sender: 'private' }, 'close')
  unsubscribe()
  renderer.emit('ssmt4:browser-storage:close', {}, 'close')
  assert.deepEqual(phases, ['check', 'close'])
  const observation = await browser.request('start', {})
  assert.deepEqual(observation, { channel: 'ssmt4:browser-storage', args: ['start', {}] })
})
