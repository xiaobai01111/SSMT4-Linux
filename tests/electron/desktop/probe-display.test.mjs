import assert from 'node:assert/strict'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { displayServer, gamescopeDisplay, privateDisplay, probeEnvironment, stopProcess } from '../../desktop/common/desktop-probe-display.mjs'

async function desktop(t) {
  const home = await mkdtemp(join(tmpdir(), 'ssmt4-display-'))
  t.after(() => rm(home, { recursive: true, force: true }))
  // 模拟曾经照旧文档设置过 Xwayland 的工作站，绝不执行真实的显示服务。
  t.mock.property(process, 'env', {
    DISPLAY: ':0', WAYLAND_DISPLAY: 'wayland-1', WAYLAND_SOCKET: '9', XDG_RUNTIME_DIR: home,
    PATH: home, SSMT4_TEST_XWAYLAND: '/bin/false', XDG_ACTIVATION_TOKEN: 'desktop', DESKTOP_STARTUP_ID: 'launcher',
  })
  return home
}

test('旧 Xwayland 设置下仍只在私有 Xvfb 创建测试窗口', async t => {
  const home = await desktop(t)
  const bin = join(home, 'target/check-tools/bin')
  await mkdir(bin, { recursive: true })
  // 只在没有宿主桌面连接且启用独立屏幕时，经 displayfd 告知就绪。
  // 留出读端接收编号的时间，避免短命夹具的退出事件抢在管道数据之前。
  await writeFile(join(bin, 'Xvfb'), `#!/bin/sh
test -z "$DISPLAY$WAYLAND_DISPLAY$WAYLAND_SOCKET$XDG_ACTIVATION_TOKEN$DESKTOP_STARTUP_ID" || exit 1
case "$*" in *"-screen 0 1280x800x24") echo 42 >&3 ;; *) exit 2 ;; esac
exec /bin/sleep 5
`, { mode: 0o700 })
  const env = probeEnvironment(home, home)
  const server = await displayServer(env)
  try {
    assert.equal(await privateDisplay(server), ':42')
    // 清除连接只应作用于测试子进程，同一终端后续的开发启动仍需原桌面。
    assert.equal(process.env.DISPLAY, ':0')
    assert.equal(process.env.WAYLAND_DISPLAY, 'wayland-1')
  } finally { await stopProcess(server) }
})

test('显式指定的 Xvfb 不存在时提示配置方法并拒绝回退', async t => {
  const home = await desktop(t)
  const missing = join(home, 'missing')
  process.env.SSMT4_TEST_XVFB = missing
  // 核对失败的实际路径，避免忽略显式配置后恰好也找不到系统 Xvfb 而误通过。
  await assert.rejects(displayServer(probeEnvironment(home, home)), error =>
    error.cause?.code === 'ENOENT' && error.cause.path === missing && /SSMT4_TEST_XVFB/.test(error.message))
})

test('只有 headless 包装器交付的显示号可用于 Gamescope 专项', async t => {
  await desktop(t)
  // 单独传 --gamescope-display 不能把原有 DISPLAY 当作隔离显示。
  assert.throws(() => gamescopeDisplay(), /desktop-probe-headless/)
  process.env.SSMT4_TEST_GAMESCOPE_DISPLAY = ':12'
  assert.equal(gamescopeDisplay(), ':12')
})
