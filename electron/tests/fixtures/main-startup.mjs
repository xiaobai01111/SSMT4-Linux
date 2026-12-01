import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { registerHooks } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { prepareElectron } from './main-electron.mjs'

const fixture = new URL('./main-electron.mjs', import.meta.url).href
const signals = ['SIGHUP', 'SIGINT', 'SIGTERM', 'uncaughtException', 'unhandledRejection']
const prefs = {
  theme: 'system', language: 'en', closeToTray: false, confirmExit: false, checkUpdatesOnStart: false,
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

async function nativeHelper(root, hello) {
  const pending = hello.needsAttention
  const active = { config: join(root, 'config'), data: join(root, 'data'), logs: join(root, 'logs') }
  const storage = { active, next: active, overrides: { data: null, config: null }, pending, resourceMissing: pending }
  // 迁移期间 next 和 active 可以相同；挂起标志才决定是否需要引导及重启。
  const helper = join(root, 'desktop-host')
  // 启动前存储探测和页面内重读由同一个私有宿主完成，不借用本机数据。
  const storageReply = JSON.stringify(storage), preferencesReply = JSON.stringify(prefs)
  // 原生夹具故意携带私有字段，用来验证主进程不会把恢复载荷直接给页面。
  // 重启后才会有发布回执；受限窗口的待办不能用同一时间戳表示。
  // 夹具模拟字段过滤，不承担原生阻断条件或 SQLite 发布的验证。
  const metadata = JSON.stringify({
    reportId: 'a'.repeat(64), directory: join(root, 'Metadata'), startedAt: 1, closedAt: null,
    interrupted: false, mode: hello.mode, pending,
    items: [{ id: 'c'.repeat(64), kind: 'config', key: 'global', state: 'changed', fields: ['language'],
      actions: ['restore', 'accept'], generation: 2, payload: { private: 42 } }],
    rebuiltAt: hello.mode === 'normal' ? 1712345000456 : null,
    ...(hello.mode === 'recovery' ? { rebuild: {
      blocker: null,
      items: [
        { kind: 'game_launch_profiles', key: 'demo', status: 'trusted', needsConfiguration: ['arguments'], payload: { private: 42 } },
        { kind: 'game_directory_imports', key: 'demo', status: 'original', needsConfiguration: [], path: '/private/original' },
        { kind: 'database', key: '*', status: 'unavailable', needsConfiguration: [], sql: 'private' },
        { kind: 'download-history', key: 'archive', status: 'archive', needsConfiguration: [] },
      ],
      payload: 'private',
    } } : {}),
  })
  const history = JSON.stringify({ rows: [{ kind: 'history', key: 'job', jobId: '9007199254740993',
    status: 'finished', hidden: true, payload: 'private' }], nextCursor: null })
  const ready = JSON.stringify(hello)
  // 完成口由测试切换回执，以区分读取成功和提交成功。
  // 直启模式由助手写首帧，再通过 stdin 区分显式封存与中断。
  const program = `#!/bin/sh
printf '%s\\n' "$*" >> "$SSMT4_TEST_CALLS"
case "$1" in
  metadata-session)
    printf '%s\\n' '${ready}'
    if IFS= read -r line; then printf 'session %s\\n' "$line"; else printf 'session eof\\n'; fi >> "$SSMT4_TEST_CALLS" ;;
  ui-storage) printf '%s\\n' '${storageReply}' ;;
  ui-preferences) printf '%s\\n' '${preferencesReply}' ;;
  ui-onboarding)
    case "$*" in
      ui-onboarding) printf '%s\\n' '{"status":"started","version":"2.3.4"}' ;;
      'ui-onboarding complete') printf '%s\\n' "$SSMT4_TEST_ONBOARDING_REPLY" ;;
      *) exit 65 ;;
    esac ;;
  ui-metadata)
    case "$2" in
      browser-observe) cat >/dev/null; printf '%s\\n' '{"mode":"normal"}' ;;
      history) printf '%s\\n' '${history}' ;;
      plan|rebuild)
        cat > "$SSMT4_TEST_PLAN"
        if grep -q '"reportId":"bbbb' "$SSMT4_TEST_PLAN"; then
          printf '{"kind":"businessError","errorCode":"METADATA_REPORT_STALE","operationId":"%s"}\\n' "$SSMT4_OPERATION_ID" >&2
          exit 1
        fi
        if grep -q '"reportId":"dddd' "$SSMT4_TEST_PLAN"; then
          printf '{"kind":"businessError","errorCode":"METADATA_OPERATION_FAILED"}\\n' >&2
          exit 1
        fi
        printf '%s\\n' '${metadata}' ;;
      status|check|cancel) printf '%s\\n' '${metadata}' ;;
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
  const run = prepareElectron(root, options)
  const pending = options.pending ?? false
  const mode = options.recovery ? 'recovery' : 'normal'
  const hello = { sessionId, mode, profile: join(root, options.recovery ? 'private-profile' : 'data/electron'),
    needsAttention: pending, resourceMissing: pending && mode === 'normal' }
  const helper = await nativeHelper(root, hello)
  // 托管模式没有直启助手，同样的回执由 Rust 监督者通过环境传入。
  const handshake = options.managed ? JSON.stringify(hello) : undefined
  const closed = join(root, 'closed'), restart = join(root, 'restart')
  const calls = join(root, 'calls'), plan = join(root, 'plan.json')
  // 已有下载地址不派生第二个下载宿主。用例不会向它发送业务命令。
  localEnvironment(t, {
    HOME: root,
    SSMT4_HOST_BINARY: helper, SSMT4_DESKTOP_PORT: options.port, SSMT4_LOCAL_MINIDUMPS: '0',
    SSMT4_PROTON_SOCKET: join(root, 'inherited.sock'), SSMT4_LOG_SOCKET: undefined,
    SSMT4_METADATA_HANDSHAKE: handshake,
    SSMT4_METADATA_CLOSED_FILE: options.managed ? closed : undefined,
    SSMT4_RESTART_FILE: options.managed ? restart : undefined,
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
    if (name === 'electron' || name === './shared/channel.mjs') return next(fixture, context)
    // 其余模块继续按实际路径解析，不能绕过主进程的绑定顺序。
    return next(name, context)
  } })
  // Node 每个测试文件有独立进程。只用真实模块地址，让 V8 合并多种启动情形。
  try { await import('../../main.mjs') }
  finally { hook.deregister() }
  return { root, run, closed, restart, calls, plan, hello }
}
