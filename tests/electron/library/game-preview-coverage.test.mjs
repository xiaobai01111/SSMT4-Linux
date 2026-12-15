import assert from 'node:assert/strict'
import { registerHooks } from 'node:module'
import { test } from 'node:test'
import { setImmediate } from 'node:timers/promises'
import { computed, effectScope, nextTick, reactive, ref, shallowRef, watch } from 'vue'
import { launchDefaults } from '../../../src/features/games/launch.ts'
import { runtimeDefaults } from '../../../src/features/games/runtime.ts'

// Node 不经过 Nuxt 构建；只补齐别名和自动导入，watch 与组件内使用同一套 Vue 实现。
const hook = registerHooks({ resolve(name, context, next) {
  return next(name.startsWith('@/') ? new URL('../../../src/' + name.slice(2) + '.ts', import.meta.url).href : name, context)
} })
const { useGameCommandPreview } = await import('../../../src/composables/games/useGameCommandPreview.ts')
const { useGameLaunchPaths } = await import('../../../src/composables/games/useGameLaunchPaths.ts')
hook.deregister()

function previewPage(t, gameProfiles) {
  // 不挂载 DOM：这里只验证状态派生、宿主交互与注销时机。
  const scope = effectScope(), logs = []
  t.mock.timers.enable({ apis: ['setTimeout'] })
  const browser = {
    ssmt4Desktop: gameProfiles && { gameProfiles }, ssmt4Logging: { write: async entry => logs.push(entry) },
    setTimeout: (...args) => setTimeout(...args), clearTimeout: id => clearTimeout(id),
  }
  const autoImports = { ref, watch, computed, shallowRef, window: browser }
  Object.assign(globalThis, autoImports)
  t.after(() => {
    // 离开页面时应先销毁监听，否则旧的计时器还可能调用发行已不可见的草稿。
    scope.stop()
    for (const key of Object.keys(autoImports)) delete globalThis[key]
  })
  // 手动推进防抖时钟，并等待助手 Promise 与 Vue 队列交付同一轮更新。
  const advance = async (ms = 200) => { t.mock.timers.tick(ms); await setImmediate() }
  return { scope, logs, advance }
}

// 真实的配置缺省值保留完整请求结构，而不是只拼一份测试参数。
const draft = () => reactive({ gameId: 'wwmi', target: null, launch: launchDefaults(), runtime: runtimeDefaults() })

test('浏览器预览保留待宿主解析的符号，并扩展用户已提供的路径', async t => {
  // 没有宿主时仍能预览命令，但不能猜测需要原生解析的目录。
  const { scope } = previewPage(t), input = draft()
  const { command, pending } = scope.run(() => useGameCommandPreview(() => input))
  assert.equal(command.value, '')
  // 未选择工作目录时按可执行文件位置推断，不将空前缀替换为其他目录。
  Object.assign(input.launch, { executable: 'game.exe', args: '--game=${GAME_DIR} --prefix=${PREFIX}' })
  await nextTick()
  assert.equal(command.value, 'game.exe --game=. --prefix=${PREFIX}')
  Object.assign(input.launch, { executable: '/game.exe', prefix: '/tmp/prefix path', args: 'wrapper "%command%" ${GAME_DIR} "${PREFIX}"' })
  await nextTick()
  assert.equal(command.value, 'wrapper "/game.exe" / "/tmp/prefix path"')
  input.launch.cwd = '/tmp/selected game'
  await nextTick()
  assert.equal(command.value, 'wrapper "/game.exe" /tmp/selected game "/tmp/prefix path"')
  assert.equal(pending.value, false)
})

test('桌面预览合并输入，切换游戏后不交付旧命令', async t => {
  // 分开控制宿主响应与防抖时间，确保旧请求确实已经发出。
  const stale = Promise.withResolvers()
  const preview = t.mock.fn(id => id === 'wwmi' ? stale.promise : Promise.resolve({ value: { command: 'new command' } }))
  const { scope, advance } = previewPage(t, { preview }), input = draft()
  const state = scope.run(() => useGameCommandPreview(() => input))
  // 草稿更新重置防抖期限；旧版内容不会出现在宿主收到的第一条请求。
  await advance(199)
  input.launch.args = '--edited'
  await nextTick()
  await advance(199)
  assert.equal(preview.mock.callCount(), 0)
  await advance(1)
  const expectedDraft = JSON.stringify({ launch: input.launch, runtime: input.runtime })
  assert.deepEqual(preview.mock.calls[0].arguments, ['wwmi', expectedDraft])
  assert.equal(state.pending.value, true)
  input.gameId = 'zzmi'
  await nextTick()
  await advance()
  assert.equal(state.command.value, 'new command')
  assert.equal(state.pending.value, false)
  // 原生回执最后到达，不能覆盖本页已经采用的新命令。
  stale.resolve({ value: { command: 'old command' } })
  await setImmediate()
  assert.equal(state.command.value, 'new command')
})

test('关联的本体入口更新后重新预览，已关联的失败提示随成功清除', async t => {
  // 主进程已记录的错误应复用编号，不从渲染器重复写日志。
  const hostFailure = { error: '暂时没有入口', operationId: 'abc-42-de' }
  const replies = [hostFailure, { value: { command: 'registered command' } }]
  const preview = t.mock.fn(async () => replies.shift())
  const { scope, advance, logs } = previewPage(t, { preview }), input = draft()
  const installed = { entryInPrefix: true, prefix: '/tmp/managed' }
  input.target = [installed, { entry: '' }]
  const state = scope.run(() => useGameCommandPreview(() => input))
  await advance()
  assert.equal(state.error.value, 'game.launch.previewFailed [诊断 abc-42-de]')
  assert.equal(state.pending.value, false)
  // 启动器收据和草稿没变；正文补录后也要让宿主重新解析。
  input.target = [installed, { entry: 'bin/Game.exe' }]
  await nextTick()
  assert.equal(state.error.value, '')
  await advance()
  assert.deepEqual(preview.mock.calls[1].arguments, preview.mock.calls[0].arguments)
  assert.equal(state.command.value, 'registered command')
  assert.deepEqual(logs, [])
})

test('自动路径仅在线时推导，手动路径仍可解析且错误不覆盖草稿', async t => {
  const resolved = { executable: '/game/run.exe', cwd: '/game' }
  const replies = [{ value: resolved }, { error: '文件已移除' }]
  const paths = t.mock.fn(async () => replies.shift())
  const { scope, advance, logs } = previewPage(t, { paths })
  const input = reactive({ gameId: 'wwmi', installation: { online: false }, executable: '', mode: 'proton' })
  const { paths: displayed } = scope.run(() => useGameLaunchPaths(() => ({ ...input })))
  await advance()
  assert.equal(paths.mock.callCount(), 0)
  input.installation = { online: true }
  await nextTick()
  await advance()
  assert.deepEqual(displayed.value, resolved)
  const manual = '/tmp/manual game.exe'
  // 手动路径不需要在线安装；查询只发送必需的两个草稿设置。
  Object.assign(input, { installation: { online: false }, executable: manual })
  await nextTick()
  assert.equal(displayed.value, undefined)
  await advance()
  const expectedDraft = JSON.stringify({ launch: { executable: manual }, runtime: { mode: 'proton' } })
  assert.deepEqual(paths.mock.calls[1].arguments, ['wwmi', expectedDraft])
  assert.equal(input.executable, manual)
  assert.equal(displayed.value, undefined)
  // 命令预览和路径预览的诊断必须能够按阶段区分。
  assert.equal(logs[0].phase, 'paths')
})

test('导入页比较真实路径，忽略旧任务回执、官方启动器和不可用的登记', async t => {
  const stale = Promise.withResolvers()
  const active = { jobId: '42', root: '/external', entry: 'Bin/game.exe', state: 'ready', associated: false, prefixLauncher: false }
  const registered = '/external/Bin/game.exe'
  const replies = [stale.promise, { value: { executable: registered, cwd: '/external/Bin' } }, { error: '不可读' }]
  const paths = t.mock.fn(async () => replies.shift())
  const { scope, advance } = previewPage(t, { paths })
  const input = reactive({ gameId: 'sample', imported: active, executable: '/alias.exe', mode: 'proton', compareOnly: true })
  const { conflict } = scope.run(() => useGameLaunchPaths(() => ({ ...input })))
  await advance()
  // 新登记先返回同一入口的别名，随后完成的旧查询不能错误地恢复冲突提示。
  input.imported = { ...active, jobId: '43' }
  await nextTick()
  await advance()
  stale.resolve({ value: { executable: '/other.exe', cwd: '/' } })
  await setImmediate()
  assert.equal(conflict.value, undefined)

  // 旧盘上的自定义主程序已不可读时仍能恢复自动，但不能声称已核实路径不同。
  input.executable = '/missing.exe'
  await nextTick()
  await advance()
  assert.deepEqual(conflict.value, { registered, custom: input.executable, native: false, unresolved: true })
  for (const patch of [{ associated: true }, { prefixLauncher: true }, { state: 'offline' }]) {
    input.imported = { ...active, ...patch }
    await nextTick()
    await advance()
    assert.equal(conflict.value, undefined)
  }
  // 没有手动覆盖或与原路径完全一致的配置不需要额外的宿主查询。
  input.imported = active
  for (const executable of [registered, active.entry, '']) {
    input.executable = executable
    await nextTick()
    await advance()
    assert.equal(conflict.value, undefined)
  }
  assert.equal(paths.mock.callCount(), 3)
})
