// 图形验收只给临时 HOME 中的登记项指定测试程序；不会安装、启动或改动玩家的游戏。
import { execFileSync } from 'node:child_process'
import { access, mkdir, symlink, writeFile } from 'node:fs/promises'
import { join } from 'node:path'

// 程序只在观察到 release 后退出；同步点分别验证开窗边界与最后一页排空。
// 第二次运行超过单批上限、低于采集器容量，磁盘核对可定位转发缺号。
const script = `#!/bin/sh
# 第二次启动有自己的标记，避免让正在测试的实时查看器把新记录当成回放。
if [ -f release ]; then
  # 同级编号覆盖跨批 FIFO；不靠分段休眠让队列追上生产者。
  awk 'BEGIN { for (i = 1; i <= 96; i++) printf "warning: gui_game_burst_%03d\\n", i }'
  printf 'warning: gui_after_capture_disabled\\n'
  exit 5
fi
printf 'warning: gui_before_watch\\n'
: > ready
n=0
emitted=0
while [ ! -f release ]; do
  n=$((n+1)); [ "$n" -lt 600 ] || exit 42
  if [ "$emitted" -eq 0 ] && [ -f watch-ready ]; then
    # 由真实子进程发重复行；末行让组行器马上交付前两行。
    printf 'warning: gui_watch_ready\\nwarning: gui_watch_ready\\nwarning: fixture_sync\\n'
    emitted=1
  fi
  sleep .1
done
printf 'error: --token=gui-test-private-value\\n' >&2
printf 'error: gui_after_watch\\n    at probe_frame (fixture:1:1)\\n' >&2
# 留一个短命后代持有输出管道，覆盖游戏退出失败同时采集未完成的情况。
sleep 1 &
exit 5
`

// 只给会实际启动游戏的夹具借用用户 systemd；图形、日志和通用会话总线继续隔离。
async function connectUserManager(runtime) {
  const userRuntime = process.env.XDG_RUNTIME_DIR
  if (!userRuntime) throw new Error('游戏实测需要可用的 systemd 用户服务。')
  const manager = join(userRuntime, 'systemd', 'private')
  const local = join(runtime, 'systemd')
  try {
    await access(manager)
    await mkdir(local, { mode: 0o700 })
    await symlink(manager, join(local, 'private'))
  } catch (cause) {
    throw new Error('无法接入游戏实测需要的用户 systemd。', { cause })
  }
}

export async function seedGame(env) {
  await connectUserManager(env.XDG_RUNTIME_DIR)
  // 有参数的保存与桌面窗口使用同一个 Node 解析器。
  const helperEnv = { ...env, SSMT4_RUNTIME_NODE: process.execPath }
  const helper = (args, input) => execFileSync(env.SSMT4_HOST_BINARY, args, { env: helperEnv, input, encoding:'utf8' })
  helper(['storage-bootstrap'])
  // 游戏库读取会按资源包重新登记。复用临时库里的登记，不手写会被同步删除的 SQLite 行。
  const [game] = JSON.parse(helper(['resource-update','games']))
  if (!game) throw new Error('隔离的游戏库未载入资源测试所需的登记项')
  const {id} = game
  const exe = join(env.HOME, 'gui-log-probe')
  try {
    await writeFile(exe, script, {mode:0o700})
    // 同一次启动同时核对实参、有效环境和日志里可见的合成凭据。
    helper(['ui-game-profile', 'save', id], JSON.stringify({info:{displayName:'gui-log-probe'},runtime:{mode:'native'},
      launch:{executable:exe,cwd:env.HOME,args:'-windowed --token=gui-test-private-value',
        env:[{key:'PROBE_MODE',value:'1'}]}}))
    helper(['ui-preferences','home-games','add',id])
  } catch (cause) { throw new Error('无法给临时游戏库配置原生测试程序', {cause}) }
  return { logs: join(env.HOME, '.SSMT4-Linux', 'logs') }
}
