// 调试管道只在测试窗口中打开。应用宿主、离线维护及游戏工作进程都不继承 CDP。
import { spawn } from 'node:child_process'
import { createReadStream, createWriteStream } from 'node:fs'
import { readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { connectDesktop, until } from './desktop-probe-cdp.mjs'
import { stopProcess } from './desktop-probe-display.mjs'
// 启动器记录命名空间、进程凭据和套接字，供真实窗口探针独立核对。

// 每次运行重建启动器和窗口登记文件，避免复用上一轮遗留的 FIFO。
export async function installProbeRuntime(env) {
  const runtime = join(env.HOME, 'probe-electron')
  const launcher = `#!/bin/sh
set -eu
# Electron 也供 Node 工作进程使用；不能为这些进程打开调试管道。
if [ -n "\${ELECTRON_RUN_AS_NODE-}" ]; then exec "\${SSMT4_TEST_ELECTRON:-electron}" "$@"; fi
if [ -n "\${SSMT4_BROWSER_MAINTENANCE_PROFILE-}" ]; then
  printf 'offline\\n' >> "$HOME/offline-runs"
  exec "\${SSMT4_TEST_ELECTRON:-electron}" --ozone-platform=x11 --disable-gpu --disable-background-networking "$@"
fi
# 先准备两条 FIFO 和进程证据，再通知测试进程可以附着。
p=$(mktemp -d "$HOME/cdp.XXXXXXXX")
mkfifo -m 600 "$p/in" "$p/out"
readlink /proc/self/ns/mnt > "$p/window-mount"
# 只记录交给 Chromium 的档案参数，保留重复项供探针核对。
for arg in "$@"; do
  case "$arg" in --user-data-dir=*) printf '%s\\n' "$arg" ;; esac
done > "$p/window-profile"
grep -E '^(Uid|Cap(Prm|Eff|Amb)):' "/proc/$$/status" > "$p/window-credentials"
printf '%s\\n' "\${SSMT4_DOWNLOAD_SOCKET-}" > "$p/download-socket"
printf '%s\\n' "$p" >> "$HOME/rounds"
exec "\${SSMT4_TEST_ELECTRON:-electron}" --ozone-platform=x11 --disable-gpu --disable-background-networking --remote-debugging-pipe "$@" 3<"$p/in" 4>"$p/out"
`
  try {
    await writeFile(runtime, launcher, { mode: 0o700 })
    await writeFile(join(env.HOME, 'rounds'), '', { mode: 0o600 })
  } catch (cause) {
    throw new Error('无法在私有 HOME 安装桌面探针启动器', { cause })
  }
  return runtime
}

export async function connectRound(child, env, index) {
  // 监督者跨窗口重启保持不变，但每个窗口只附着当轮登记的管道。
  const path = await until(async () => {
    if (child.exitCode !== null || child.signalCode !== null) throw new Error(`桌面宿主提前退出：${child.exitCode ?? child.signalCode}`)
    return (await readFile(join(env.HOME, 'rounds'), 'utf8')).trim().split('\n')[index]
  }, `第 ${index + 1} 个窗口`)
  const input = createWriteStream(join(path, 'in')), output = createReadStream(join(path, 'out'))
  // 监督者异常结束时关闭本端，避免测试进程还在等待 FIFO。
  child.once('exit', () => { input.destroy(); output.destroy() })
  return connectDesktop(child, [null, null, null, input, output])
}

// 宿主进程出错时，首轮附着不等待窗口轮询耗尽时限。
export async function probeWindow(root, env, stderr = 'inherit') {
  const runtime = await installProbeRuntime(env)
  const child = spawn(env.SSMT4_HOST_BINARY, ['desktop'], { cwd: root, env: { ...env, SSMT4_ELECTRON: runtime }, stdio: ['ignore', 'ignore', stderr] })
  try {
    return { child, cdp: await Promise.race([connectRound(child, env, 0), new Promise((_, reject) => child.once('error', reject))]) }
  } catch (cause) {
    await stopProcess(child)
    throw cause
  }
}
