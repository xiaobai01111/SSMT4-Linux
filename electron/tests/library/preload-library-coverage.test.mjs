import assert from 'node:assert/strict'
import { test } from 'node:test'
import preload from '../fixtures/coverage-preload.cjs'

const load = () => preload.loadPreload(new URL('../../preload.cjs', import.meta.url))

test('游戏配置的预览和写入不会进入启动通道', async () => {
  // 带空格前缀作为真实路径整体交付，不能拆成命令行片段。
  const { ssmt4Desktop: desktop } = load()
  const game = 'wwmi', draft = '{"launch":{"executable":"/tmp/other.exe"}}'
  const p = desktop.gameProfiles
  // 启动没有草稿参数；渲染器预览未保存的配置不改变持久化的启动行为。
  const savedProfile = p.read(game)
  const commands = [
    [savedProfile, ['read', game]],
    [p.save(game, draft), ['save', game, draft]],
    [p.preview(game, draft), ['preview', game, draft]],
    [p.migotoCheck(game, draft), ['migoto-check', game, draft]],
    [p.paths(game, draft), ['paths', game, draft]],
    [p.launch(game, draft), ['launch', game]],
    [p.launchPublisher(game, '9007199254740993'), ['launch-publisher', game, '9007199254740993']],
    [p.session(game), ['session', game]],
    [p.stop(game, 'session-2'), ['stop', game, 'session-2']],
    [p.prefix('open-prefix', game, '/tmp/prefix'), ['open-prefix', game, '/tmp/prefix']],
  ]
  for (const [reply, args] of commands) assert.deepEqual(await reply, { channel: 'ssmt4:game-profile', args })
  assert.deepEqual(await desktop.chooseGamePath('file'), { channel: 'ssmt4:choose-game-path', args: ['file'] })
})

test('3DMigoto 本地操作只携带来源和任务号，原生端选择路径', async () => {
  // 安装任务号采用十进制文本，保留超过 JS 安全整数范围的低位。
  const { ssmt4Desktop: { migoto } } = load()
  const source = 'wwmi', task = '9007199254740993'
  const packages = { library: 'v1.1.0', importer: 'v2.0.0' }
  const operation = { kind: 'import', enabled: true }
  // 来源与版本分开传递，不能把发行地址误放进配置操作。
  const savedConfig = migoto.read()
  const commands = [
    [savedConfig, ['read']],
    [migoto.save({ enabled: false }), ['save', { enabled: false }]],
    [migoto.local(source), ['local', { source }]],
    [migoto.releases(source), ['releases', { source }]],
    [migoto.deploy(source, task, 'dx11', packages), ['deploy', { importer: source, taskId: task, mode: 'dx11', packages }]],
    [migoto.undeploy(source, task, 'wwmi-dx12'), ['undeploy', { importer: source, taskId: task, mode: 'wwmi-dx12' }]],
    [migoto.mods(source, task, operation, '/tmp/renderer-path'), ['mods', { game: source, task, operation }]],
    [migoto.openModFolder(source, task), ['mod-folder', { game: source, task }]],
    [migoto.openModFolder(source, task, 'package:skin'), ['mod-folder', { game: source, task, id: 'package:skin' }]],
    [migoto.inspectModAssets(source, task), ['inspect-mod-assets', { game: source, task }]],
    [migoto.openModAssets(source, task), ['open-mod-assets', { game: source, task }]],
  ]
  for (const [reply, args] of commands) assert.deepEqual(await reply, { channel: 'ssmt4:migoto', args })
})

test('远程 Mod 只按站点和稳定编号请求文件', async () => {
  // 令牌为空时选择清除动作，避免把清除误作无效保存。
  const { ssmt4Desktop: { remoteMods: remote } } = load()
  const game = 'wwmi', provider = 'nexus', item = 123, token = 'fixture-token'
  const commands = [
    [remote.sources(game), { kind: 'sources' }],
    [remote.catalog(game, provider, '纹理', 2), { kind: 'catalog', provider, query: '纹理', page: 2 }],
    [remote.description(game, provider, item), { kind: 'description', provider, item }],
    [remote.details(game, provider, item), { kind: 'details', provider, item }],
    [remote.nexusToken(game, token), { kind: 'save-nexus-token', token }],
    [remote.nexusToken(game, null), { kind: 'clear-nexus-token' }],
  ]
  for (const [reply, operation] of commands) assert.deepEqual(await reply, { channel: 'ssmt4:migoto', args: ['remote-mods', { game, operation }] })
})

test('运行库类别固定且仅显式刷新绕过缓存', async () => {
  // 三种运行库共用前端形状但各有独立 IPC 通道，避免误删另一类资源。
  const { ssmt4Desktop: desktop } = load()
  for (const kind of ['proton', 'dxvk', 'vkd3d']) {
    // 不把字符串 "true" 或普通列表查询升级成需要联网的强制刷新。
    const channel = 'ssmt4:' + kind, versions = desktop[kind]
    assert.deepEqual(await versions.remote(), { channel, args: ['remote'] })
    assert.deepEqual(await versions.remote('true'), { channel, args: ['remote'] })
    assert.deepEqual(await versions.remote(true), { channel, args: ['remote', '--refresh'] })
    assert.deepEqual(await versions.local(), { channel, args: ['local'] })
    const removal = await versions.remove('release-2')
    assert.deepEqual(removal, { channel, args: ['remove', 'release-2'] })
  }
  assert.deepEqual(await desktop.proton.importInstalled(), { channel: 'ssmt4:proton', args: ['import'] })
  assert.deepEqual(await desktop.proton.forget('/tmp/Proton 9'), { channel: 'ssmt4:proton', args: ['forget', '/tmp/Proton 9'] })
  assert.equal(desktop.dxvk.importInstalled, undefined)
  assert.equal(desktop.vkd3d.forget, undefined)
})

test('进度订阅不暴露宿主事件，清理只移除自己的订阅', () => {
  // 用两个并行订阅模拟设置页和状态栏各自管理生命周期。
  const { ssmt4Desktop: desktop, renderer } = load()
  const first = [], second = []
  const dispose = desktop.onResourceProgress((...args) => first.push(args))
  desktop.onResourceProgress((...args) => second.push(args))
  const event = { sender: 'host' }, firstPage = { percent: 12 }, nextPage = { percent: 34 }
  // 普通 IPC 事件不能误入更新进度回调；卸载一个监听器不影响另一个。
  renderer.emit('ssmt4:version-progress', event, firstPage)
  renderer.emit('ssmt4:resource-progress', event, firstPage)
  dispose()
  renderer.emit('ssmt4:resource-progress', event, nextPage)
  assert.deepEqual(first, [[firstPage]])
  assert.deepEqual(second, [[firstPage], [nextPage]])
})
