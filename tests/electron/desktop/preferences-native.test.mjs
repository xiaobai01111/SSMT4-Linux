import assert from 'node:assert/strict'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'
import { accessPreferences, bindPreferences, bindGithubToken } from '../../../electron/ipc/settings.mjs'
import { bindHomeGames } from '../../../electron/ipc/library/resources.mjs'
import { attachDiagnostics } from '../../../electron/transport/log/operation.mjs'
import { helperPath } from '../../../electron/transport/helper.mjs'

async function nativeFixture(t, body) {
  // 不修改调用者的真实配置目录。假助手只控制原生回执；Electron 的进程和回执路径仍是产品实现。
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-preferences-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  // 窗口一旦退出夹具，二进制查找必须回到进入用例前的系统路径。
  const helper = join(root, 'preferences-helper')
  const saved = process.env.SSMT4_HOST_BINARY
  process.env.SSMT4_HOST_BINARY = helper
  t.after(() => {
    if (saved === undefined) delete process.env.SSMT4_HOST_BINARY
    else process.env.SSMT4_HOST_BINARY = saved
  })
  // 执行位与实际安装结构一致，测试不绕过 helperPath 的查找。
  await writeFile(helper, '#!/bin/sh\nset -eu\n' + body, { mode: 0o700 }).catch(cause => {
    throw new Error('无法创建偏好测试助手', { cause })
  })
  return root
}

test('安装态助手优先使用 Rust 宿主的绝对路径，否则固定使用包内二进制', async t => {
  const root = await nativeFixture(t, 'exit 0')
  const saved = process.env.SSMT4_INSTALLED_LAUNCHER
  process.env.SSMT4_INSTALLED_LAUNCHER = join(root, 'launch')
  t.after(() => {
    if (saved === undefined) delete process.env.SSMT4_INSTALLED_LAUNCHER
    else process.env.SSMT4_INSTALLED_LAUNCHER = saved
  })
  assert.equal(helperPath(root), join(root, 'preferences-helper'))
  // 相对的宿主路径必须忽略，否则改变 cwd 就可能启动其他二进制。
  process.env.SSMT4_HOST_BINARY = 'relative/ssmt4-linux'
  assert.equal(helperPath(root), join(root, 'bin/ssmt4-linux'))
})

const preferenceReply = {
  theme: 'system', language: 'en', closeToTray: true, confirmExit: false, checkUpdatesOnStart: true,
  includePrereleases: true,
  appearance: { showLinks: false, contentOpacity: 31, contentBlur: 7, titlebarHeight: 54 },
}

test('配置助手必须返回完整且可显示的偏好快照', async t => {
  const valid = JSON.stringify(preferenceReply)
  const invalid = JSON.stringify({ ...preferenceReply, appearance: { ...preferenceReply.appearance, titlebarHeight: 81 } })
  const missingFlag = JSON.stringify({ ...preferenceReply, includePrereleases: undefined })
  // 原生回执不完整时，不能用默认高度填补后当成保存成功。
  const root = await nativeFixture(t, `
    case "$*" in
      ui-preferences) echo '${valid}' ;;
      'ui-preferences theme light') echo '${invalid}' ;;
      'ui-preferences includePrereleases false') echo '${missingFlag}' ;;
      *) exit 65 ;;
    esac
  `)
  // 不完整或无法显示的写入回执都不能当成保存成功。
  assert.deepEqual(await accessPreferences(root, []), preferenceReply)
  await assert.rejects(accessPreferences(root, ['theme', 'light']), /配置助手返回了无法显示的界面偏好/)
  await assert.rejects(accessPreferences(root, ['includePrereleases', false]), /配置助手返回了无法显示的界面偏好/)
})

// 记录是否已经保存，不在磁盘、命令参数或回执里存放测试口令。
const tokenProgram = `
  test "$1:$2" = ui-preferences:github-token
  state="$0.set"
  case "\${3:-read}" in
    read) test "$#" = 2; if [ -f "$state" ]; then echo true; else echo false; fi ;;
    save)
      test "$#" = 3
      IFS= read -r token || test -n "$token"
      # 保存失败时退出码仍为零，以验证回执解析而不是子进程错误。
      if [ "$token" = 'synthetic-bad-status' ]; then printf 'unexpected:%s\\n' "$token"; exit 0; fi
      test "$token" = 'synthetic-github-token'
      touch "$state"
      echo true ;;
    clear) test "$#" = 3; rm -f "$state"; echo false ;;
    *) exit 65 ;;
  esac
`

test('令牌仅经标准输入交付，读操作有序且畸形回执不泄露明文', async t => {
  const root = await nativeFixture(t, tokenProgram)
  const page = new URL('file:///app/index.html')
  const handlers = new Map(), logs = []
  // 当前窗口主帧使用合法文件地址，否则调用只会返回授权拒绝。
  const contents = { mainFrame: { url: page.href }, ipc: { handle: (name, handler) => handlers.set(name, handler) } }
  attachDiagnostics(contents, { electron: entry => logs.push(entry) })
  bindGithubToken(contents, page, { root })
  const token = handlers.get('ssmt4:github-token')
  const event = { sender: contents, senderFrame: contents.mainFrame }
  // 首次读取不依赖其他用例设置过令牌，后续才制造同时到达的读写。
  // 排队后同时等待；先读取旧状态的错误实现会把保存后的状态报告为 false。
  assert.equal(await token(event), false)
  assert.deepEqual(await Promise.all([token(event, 'synthetic-github-token'), token(event)]), [true, true])
  const invalid = await token(event, 'synthetic-bad-status')
  assert.equal(invalid.error, 'GITHUB_TOKEN_IPC_FAILED')
  const [, failure] = logs
  assert.equal(invalid.operationId, failure.operationId)
  // 格式异常后队列仍可清除，再次读取反映的是宿主状态。
  assert.deepEqual(await Promise.all([token(event, null), token(event)]), [false, false])
  // 被拒绝的回执仍保留诊断号，但既不回显宿主原文也不污染随后读写。
  assert.deepEqual(logs.map(entry => [entry.event, entry.level]), [['save', 'INFO'], ['save', 'ERROR'], ['clear', 'INFO']])
  const evidence = JSON.stringify({ invalid, logs })
  assert.doesNotMatch(evidence, /synthetic-/)
})

test('只读配置的偏好、首页游戏和令牌写入仍返回原生错误码与诊断号', async t => {
  const preferences = JSON.stringify(preferenceReply)
  // 读取仍成功，才能把写入拒绝与助手不可用区分开。
  const root = await nativeFixture(t, `
    case "$*" in
      ui-preferences) echo '${preferences}'; exit 0 ;;
      'ui-preferences desktop-home-games') echo '{"value":{"ids":["demo"],"selected":"demo"}}'; exit 0 ;;
      'ui-preferences github-token') echo true; exit 0 ;;
      'ui-preferences theme light'|'ui-preferences language zh-CN'|'ui-preferences desktop-home-games remove demo'|'ui-preferences github-token clear') ;;
      'ui-preferences includePrereleases false') ;;
      'ui-preferences github-token save') cat >/dev/null ;;
      *) exit 65 ;;
    esac
    # 拒绝必须携带调用方生成的编号，而非测试预先知道的常量。
    printf '{"kind":"businessError","operationId":"%s","errorCode":"CONFIG_READ_ONLY"}\\n' "$SSMT4_OPERATION_ID" >&2
    exit 1
  `)
  const page = new URL('file:///app/index.html')
  const handlers = new Map(), logs = [], dockLogs = []
  const contents = {
    mainFrame: { url: page.href },
    ipc: { handle: (name, handler) => handlers.set(name, handler), on() {} },
  }
  const frame = { sender: contents, senderFrame: contents.mainFrame }
  attachDiagnostics(contents, { electron: entry => logs.push(entry) })
  bindPreferences(contents, page, { root, access: (args, id) => accessPreferences(root, args, id) })
  bindHomeGames(contents, page, { root, log: (...args) => dockLogs.push(args) })
  const invoke = (channel, ...args) => handlers.get('ssmt4:' + channel)(frame, ...args)

  // 只读状态由宿主拒绝写入，窗口仍可读取原配置。
  assert.equal(await invoke('preferences', 'includePrereleases', 'false'), null)
  for (const [channel, ...args] of [
    ['preferences', 'theme', 'light'], ['preferences', 'language', 'zh-CN'],
    ['preferences', 'includePrereleases', false],
    ['home-games', 'remove', 'demo'], ['github-token', 'synthetic-private-token'], ['github-token', null],
  ]) {
    const reply = await invoke(channel, ...args)
    assert.equal(reply.errorCode, 'CONFIG_READ_ONLY')
    assert.equal(reply.operationId, logs.at(-1).operationId)
    assert.equal(logs.at(-1).level, 'ERROR')
    assert.match(reply.operationId, /^[0-9a-f-]{36}$/)
    assert.doesNotMatch(reply.error, /\[诊断 /)
  }
  const evidence = JSON.stringify(logs)
  assert.doesNotMatch(evidence, /synthetic-private-token/, '只读错误和原生诊断不得回显令牌')
  assert.deepEqual(dockLogs, [])
  // 写入拒绝不使后续读取降级；页面仍应得到原宿主快照。
  assert.deepEqual(await invoke('preferences'), preferenceReply)
  assert.deepEqual(await invoke('home-games'), { ids: ['demo'], selected: 'demo' })
  assert.equal(await invoke('github-token'), true)
})
