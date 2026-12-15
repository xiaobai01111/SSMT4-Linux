import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { registerHooks } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { prepareElectron } from './main-electron.mjs'

const fixture = new URL('./main-electron.mjs', import.meta.url).href
// 不同模块用不同相对路径导入同一日志通道；按解析后的 URL 隔离，避免测试连接真实宿主。
const loggingTransport = new URL('../../../electron/transport/log/channel.mjs', import.meta.url).href
const launcher = new URL('../../../electron/transport/launcher.mjs', import.meta.url).href
const inheritedFiles = 'data:text/javascript,export { accessSync, constants } from "node:fs"; export const writeSync = (fd, frame) => globalThis.recordWindowFrame(fd, frame); export const fstatSync = fd => ({ isSocket: () => fd === 0 || fd === 5, isFIFO: () => fd === 1 || fd === 2 })'
const signals = ['SIGHUP', 'SIGINT', 'SIGTERM', 'uncaughtException', 'unhandledRejection']
const prefs = {
  theme: 'system', language: 'en', closeToTray: false, confirmExit: false, checkUpdatesOnStart: false,
  includePrereleases: false,
  appearance: { showLinks: true, contentOpacity: 10, contentBlur: 4, titlebarHeight: 51 },
}
const sessionId = 'bf5275a0-0346-4d5b-8ee2-59f56434f880'

function localEnvironment(t, values) {
  // 路径、显示和转储依赖进程变量；所有覆盖仅存活于本轮启动。
  for (const [key, value] of Object.entries(values)) {
    const before = process.env[key]
    if (value === undefined) delete process.env[key]
    else process.env[key] = value
    t.after(() => {
      if (before === undefined) delete process.env[key]
      else process.env[key] = before
    })
  }
}

function metadataFixtures(root, hello, metadataItems) {
  const pending = hello.needsAttention
  // 原生夹具故意携带私有字段，用来验证主进程不会把恢复载荷直接给页面。
  // 重启后才会有发布回执；受限窗口的待办不能用同一时间戳表示。
  // 夹具模拟字段过滤，不承担原生阻断条件或 SQLite 发布的验证。
  const profilePreview = {
    blocker: null,
    items: [
      { id: '1'.repeat(64), origin: 'file://', kind: 'browser-bookmarks', value: { url: 'https://example.org/private' } },
      { id: '2'.repeat(64), origin: 'http://127.0.0.1:4173', kind: 'browser-mod-preferences', value: { secret: 'private' } },
      { origin: 'http://127.0.0.1:3128', kind: 'browser-bookmarks', reason: '备份损坏', payload: 'private' },
      { origin: null, kind: 'browser', reason: '来源无法核验', path: '/private/origin' },
      { id: '3'.repeat(64), origin: 'file://', kind: 'browser-draft', reason: '游戏草稿：demo', payload: 'private' },
    ],
    credentials: 'private',
  }
  const status = {
    reportId: 'a'.repeat(64), directory: join(root, 'Metadata'), startedAt: 1, closedAt: null,
    interrupted: false, mode: hello.mode, pending,
    planProgress: pending ? { scope: 'items', phase: 'publishing', blocker: 'dataRecovery.reason.targetSpaceInsufficient', witness: '/private/source', items: [
      { kind: 'config-game', key: 'demo', verified: true, privateFieldsUnverified: true, payload: { private: 42 } },
      { kind: 'config-game', key: 'waiting', verified: false, target: '/private/target' },
    ] } : null,
    items: metadataItems ?? [{ id: 'c'.repeat(64), kind: 'config-game', key: 'demo', state: 'changed', fields: ['resolution'],
      actions: ['restore', 'accept'], generation: 2, payload: { private: 42 } }],
    rebuiltAt: hello.mode === 'normal' ? 1712345000456 : null,
    browserProfileRebuiltAt: hello.mode === 'normal' ? 1712345000789 : null,
    browserProfileRebuild: profilePreview,
    rebuild: {
      blocker: null,
      schemaOnly: false,
      items: [
        { id: '4'.repeat(64), kind: 'game_launch_profiles', key: 'demo', game: 'demo', status: 'trusted',
          needsConfiguration: ['arguments'], runtimeRefs: ['Proton: GE-Proton10-3'], payload: { private: 42 } },
        { id: '5'.repeat(64), kind: 'installed-game', key: 'demo/job', game: 'demo', status: 'trusted', needsConfiguration: [] },
        { id: '6'.repeat(64), kind: 'game_directory_imports', key: 'demo', game: 'demo', status: 'original',
          needsConfiguration: [], requires: '5'.repeat(64), path: '/private/original' },
        { kind: 'database', key: 'schema', status: 'trusted', needsConfiguration: [], sql: 'private' },
        { kind: 'database', key: '*', status: 'unavailable', needsConfiguration: [], reason: '其余记录无法核验' },
      ],
      payload: 'private',
    },
  }
  // 状态查询和安全修复共享同一份报告；两者的外层回执仍各自编码。
  const metadata = JSON.stringify(status)
  const newPlan = JSON.stringify({ ...status, planProgress: status.planProgress && { ...status.planProgress, blocker: '/private/target' } })
  // 即使形状正确，也不应把带路径和凭据的网址误报为可恢复的来源。
  const badProfileOrigin = JSON.stringify({ ...status, browserProfileRebuild: {
    blocker: null, items: [{ id: '1'.repeat(64), origin: 'http://user:pass@127.0.0.1:4173/private', kind: 'browser-bookmarks' }],
  } })
  return { status, metadata, newPlan, badProfileOrigin }
}

async function nativeHelper(root, hello, metadataItems) {
  const pending = hello.needsAttention
  const active = { config: join(root, 'config'), data: join(root, 'data'), logs: join(root, 'logs') }
  // 迁移期间 next 和 active 可以相同；挂起标志才决定是否需要引导及重启。
  const storage = { active, next: active, overrides: { data: null, config: null }, pending, resourceMissing: pending }
  const helper = join(root, 'desktop-host')
  // 启动前存储探测和页面内重读由同一个私有宿主完成，不借用本机数据。
  const storageReply = JSON.stringify(storage), preferencesReply = JSON.stringify(prefs)
  const { status, metadata, newPlan, badProfileOrigin } = metadataFixtures(root, hello, metadataItems)
  // 普通快照只供展示，只有独立重启命令可返回本轮控制位。
  const storageRestart = JSON.stringify({ restart: pending, value: storage })
  const metadataRestart = JSON.stringify({ restart: pending, value: status })
  const history = JSON.stringify({ rows: [{ kind: 'history', key: 'job', jobId: '9007199254740993',
    status: 'finished', hidden: true, payload: 'private' }], nextCursor: null })
  const repaired = JSON.stringify(pending ? { outcome: 'pending' } : {
    outcome: 'repaired', reportRebuilt: true, headResults: 2, unverifiedHeadResults: 1,
    report: status, witness: '/private/index',
  })
  const browserOffline = JSON.stringify({ outcome: 'partial', report: { ...status, reportId: '2'.repeat(64) }, witness: '/private/archive' })
  // 完成口由测试切换回执，以区分读取成功和提交成功。
  const program = `#!/bin/sh
printf '%s\\n' "$*" >> "$SSMT4_TEST_CALLS"
case "$1" in
  ui-storage)
    if [ "$2" = restart ]; then printf '%s\\n' '${storageRestart}'; else printf '%s\\n' '${storageReply}'; fi ;;
  ui-preferences) printf '%s\\n' '${preferencesReply}' ;;
  runtime-declarations) printf '%s\\n' "$SSMT4_TEST_RUNTIME" ;;
  ui-onboarding)
    case "$*" in
      ui-onboarding) printf '%s\\n' '{"status":"started","version":"2.3.4"}' ;;
      'ui-onboarding complete') printf '%s\\n' "$SSMT4_TEST_ONBOARDING_REPLY" ;;
      *) exit 65 ;;
    esac ;;
  ui-metadata)
    case "$2" in
      browser-window) cat >/dev/null; printf '%s\\n' '{"mode":"normal"}' ;;
      history) printf '%s\\n' '${history}' ;;
      plan|rebuild|rebuild-browser-profile)
        cat > "$SSMT4_TEST_PLAN"
        if grep -q '"reportId":"bbbb' "$SSMT4_TEST_PLAN"; then
          printf '{"kind":"businessError","errorCode":"METADATA_REPORT_STALE","operationId":"%s","errorParams":{"url":"https://example.org/private"}}\\n' "$SSMT4_OPERATION_ID" >&2
          exit 1
        fi
        if grep -q '"reportId":"dddd' "$SSMT4_TEST_PLAN"; then
          printf '{"kind":"businessError","errorCode":"METADATA_OPERATION_FAILED"}\\n' >&2
          exit 1
        fi
        if [ "$2" = rebuild-browser-profile ] && grep -q '"reportId":"eeee' "$SSMT4_TEST_PLAN"; then
          printf '%s\\n' '${badProfileOrigin}'
          exit 0
        fi
        if [ "$2" = plan ]; then printf '%s\\n' '${newPlan}'; exit 0; fi
        printf '%s\\n' '${metadata}' ;;
      safe-repair) printf '%s\\n' '${repaired}' ;;
      check-browser-offline) printf '%s\\n' '${browserOffline}' ;;
      check-interactive)
        printf '?'
        if [ "$(cat)" = 1 ]; then printf '%s\\n' '${metadata}'; else printf '%s\\n' '{"cancelled":true}'; fi ;;
      restart) printf '%s\\n' '${metadataRestart}' ;;
      status|check|cancel|repair-game-evidence) printf '%s\\n' '${metadata}' ;;
      *) exit 65 ;;
    esac ;;
  *) exit 65 ;;
esac
`
  await writeFile(helper, program, { mode: 0o700 }).catch(cause => {
    throw new Error('无法写入桌面启动测试助手', { cause })
  })
  return helper
}

export async function startMain(t, options) {
  const root = await mkdtemp(join(tmpdir(), 'ssmt4-main-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  const pending = options.pending ?? false
  const mode = options.recovery ? 'recovery' : 'normal'
  const hello = { sessionId, mode, profile: join(root, options.recovery ? 'private-profile' : 'data/electron'),
    runtimeSnapshot: options.runtime !== undefined,
    runtimeUnavailable: options.runtimeUnavailable ?? false,
    databaseReady: options.databaseReady ?? true, observeBrowser: options.observeBrowser ?? mode === 'normal',
    // 原生报告的旧告警不能伪装为本轮独立的引导失败。
    reportAttention: options.reportAttention ?? false,
    reason: options.reason ?? (options.recovery ? '夹具 Chromium 档案缺失' : undefined),
    needsAttention: pending, resourceMissing: pending && mode === 'normal' }
  const run = prepareElectron(root, { ...options, profile: hello.profile })
  const helper = await nativeHelper(root, hello, options.metadataItems)
  // 控制通道只接受发给这次窗口的已验证描述符，不借用真实进程的套接字。
  const frames = []
  globalThis.recordWindowFrame = (fd, frame) => {
    if (fd !== 5) throw new Error('unexpected window fd')
    frames.push(frame)
    return Buffer.byteLength(frame)
  }
  t.after(() => { delete globalThis.recordWindowFrame })
  const calls = join(root, 'calls'), plan = join(root, 'plan.json')
  // 握手从进程环境传入真实入口，不能直接把夹具对象交给窗口。
  const handshake = JSON.stringify(hello)
  // 已有下载地址不派生第二个下载宿主。用例不会向它发送业务命令。
  localEnvironment(t, {
    HOME: root,
    SSMT4_HOST_BINARY: helper, SSMT4_DESKTOP_PORT: options.port, SSMT4_LOCAL_MINIDUMPS: '0',
    SSMT4_DOWNLOAD_SOCKET: join(root, 'inherited.sock'), SSMT4_LOG_SOCKET: 'stdin',
    SSMT4_DESKTOP_WINDOW_FD: '5',
    SSMT4_METADATA_HANDSHAKE: handshake, SSMT4_TEST_RUNTIME: options.runtime,
    SSMT4_TEST_CALLS: calls, SSMT4_TEST_PLAN: plan,
    SSMT4_TEST_ONBOARDING_REPLY: '{"status":"started","version":"2.3.4"}',
  })
  const before = new Map(signals.map(name => [name, new Set(process.listeners(name))]))
  t.after(() => {
    // 主程序通常独占 Node 进程，测试只移除由本轮挂载增加的退出监听。
    for (const name of signals) {
      const previous = before.get(name)
      for (const listener of process.listeners(name)) if (!previous.has(listener)) process.off(name, listener)
    }
  })
  // 只注入 Electron API 和日志传输端，窗口、存储和权限逻辑仍运行真实入口。
  const hook = registerHooks({ resolve(name, context, next) {
    if (name === 'electron') return next(fixture, context)
    // 模拟继承的标准流和关闭套接字，不操作 Node 测试进程的实际描述符。
    if (context.parentURL === launcher) {
      if (name === 'node:fs') return next(inheritedFiles, context)
      if (name === 'node:net') return next(fixture, context)
    }
    // 按实际模块替换日志传输，不依赖导入方的相对路径。
    const resolved = next(name, context)
    return resolved.url === loggingTransport ? next(fixture, context) : resolved
  } })
  // Node 每个测试文件有独立进程。只用真实模块地址，让 V8 合并多种启动情形。
  try { await import('../../../electron/main.mjs') }
  finally { hook.deregister() }
  return { root, run, frames, calls, plan, hello }
}
