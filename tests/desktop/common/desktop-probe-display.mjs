import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdir, writeFile } from 'node:fs/promises'
import { delimiter, join, resolve } from 'node:path'

// 独立的 X 显示号无法阻止嵌套 Xwayland 在开发桌面开窗；连同激活请求一起丢弃。
const desktopKeys = new Set([
  'DISPLAY', 'WAYLAND_DISPLAY', 'WAYLAND_SOCKET', 'DESKTOP_STARTUP_ID', 'XDG_ACTIVATION_TOKEN',
  'DBUS_SESSION_BUS_ADDRESS', 'ELECTRON_RUN_AS_NODE', 'SSMT4_TEST_XWAYLAND', 'SSMT4_TEST_GAMESCOPE_DISPLAY',
])

// 所有写入和子助手都使用临时 HOME；开发桌面的总线、套接字和转储配置不能被探针继承。
export function probeEnvironment(home, root) {
  const env = { ...process.env, HOME: home, TZ: 'Asia/Shanghai', XAUTHORITY: join(home, 'Xauthority'), SSMT4_HOST_BINARY: resolve(root, 'target/debug/ssmt4-linux') }
  // 允许在项目内备好 Xvfb 和 Electron，优先使用系统命令，不改调用者的 PATH。
  env.PATH = [env.PATH, resolve(root, 'target/check-tools/bin')].filter(Boolean).join(delimiter)
  // 即使调用者已有 XDG 配置，也不能让 Chromium 打开真实用户档案。
  for (const [key, name] of Object.entries({ STATE_HOME: 'state', CONFIG_HOME: 'config', CACHE_HOME: 'cache', DATA_HOME: 'data', RUNTIME_DIR: 'run' })) env[`XDG_${key}`] = join(home, name)
  for (const key of Object.keys(env)) {
    if (desktopKeys.has(key) || (key.startsWith('SSMT4_') && key !== 'SSMT4_HOST_BINARY' && !key.startsWith('SSMT4_TEST_'))) delete env[key]
  }
  return env
}

function field(bytes) {
  // Xauthority 的字段长度使用大端顺序，Cookie 写原始字节而非十六进制文本。
  const size = Buffer.alloc(2)
  size.writeUInt16BE(bytes.length)
  return Buffer.concat([size, bytes])
}

export async function displayServer(env) {
  // 通配显示编号由 X server 分配；每轮仍需独立的随机授权 Cookie。
  const fields = [Buffer.alloc(0), Buffer.alloc(0), Buffer.from('MIT-MAGIC-COOKIE-1'), randomBytes(16)].map(field)
  try {
    await writeFile(env.XAUTHORITY, Buffer.concat([Buffer.from([255, 255]), ...fields]), { mode: 0o600 })
    await mkdir(env.XDG_RUNTIME_DIR, { mode: 0o700 })
  } catch (cause) {
    throw new Error('无法为隔离显示服务建立私有授权与运行目录', { cause })
  }
  const flags = ['-displayfd', '3', '-nolisten', 'tcp', '-auth', env.XAUTHORITY]
  const options = { env, stdio: ['ignore', 'ignore', 'inherit', 'pipe'] }
  const server = spawn(env.SSMT4_TEST_XVFB || 'Xvfb', [...flags, '-screen', '0', '1280x800x24'], options)
  try {
    await once(server, 'spawn')
    return server
  } catch (cause) {
    throw new Error('无法启动静默显示服务，请安装 Xvfb 或用 SSMT4_TEST_XVFB 指定可执行文件。', { cause })
  }
}

export function gamescopeDisplay() {
  // 由 headless 包装器在私有命名空间内传入；单独指定命令行参数不能使用宿主 DISPLAY。
  const display = process.env.SSMT4_TEST_GAMESCOPE_DISPLAY
  assert.match(display ?? '', /^:\d+$/, '请通过 desktop-probe-headless.sh 启动 Gamescope 专项检查')
  return display
}

export async function privateDisplay(child) {
  // displayfd 就绪前不能启动窗口；子进程先退出时不等待不存在的编号。
  const display = await Promise.race([once(child.stdio[3], 'data').then(([v]) => String(v).trim()), once(child, 'exit').then(() => { throw new Error('无法启动隔离的显示服务') })])
  assert.match(display, /^\d+$/)
  return `:${display}`
}

export async function stopProcess(child) {
  if (!child?.pid || child.exitCode !== null || child.signalCode !== null) return
  // 先订阅 exit，再发信号；正常退出前不能移除子进程仍在使用的临时 HOME。
  const ended = once(child, 'exit')
  const deadline = setTimeout(() => child.kill('SIGKILL'), 5000)
  child.kill('SIGTERM')
  try { await ended } finally { clearTimeout(deadline) }
}
