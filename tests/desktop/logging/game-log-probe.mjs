// 图形验收只给临时 HOME 中的登记项指定测试程序；不会安装、启动或改动玩家的游戏。
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { access, mkdir, readFile, readdir, readlink, symlink, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { browserProfilePath } from '../recovery/metadata-browser-archive.mjs'

// 原始记录与测试脚本的两个输出流对应；普通会话的清洗不应改写这两份文件。
export async function verifyRawLogs(logs) {
  const directory = join(logs, 'game-raw')
  const [stderr, stdout, excess] = (await readdir(directory)).sort()
  assert.equal(excess, undefined, '关闭捕获后不能为第二次启动增加文件')
  assert.match(stdout, /\.stdout\.log$/)
  assert.equal(stderr, stdout.replace(/\.stdout\.log$/, '.stderr.log'))
  // 两路按原字节保存，不能去重、格式化或混用文件。
  const [output, errors] = await Promise.all([readFile(join(directory, stdout), 'utf8'), readFile(join(directory, stderr), 'utf8')])
  const prefix = '[Vulkan Loader] INFO: Opening /fixture/Driver 1/'
  assert.equal(output, `${prefix}gui_before_watch.json\n${prefix}gui_watch_ready.json\n${prefix}gui_watch_ready.json\nwarning: fixture_sync\n`)
  assert.equal(errors, `error: --token=gui-test-private-value\n    at probe_frame (/fixture/gui-private-env-value.js:1:1)\ngui-private-env-value\n${prefix}gui_after_watch.json\n`)
}

// 普通窗口、游戏与下载宿主共用原挂载空间，Chromium 档案固定在 XDG 数据目录。
export async function verifyGameNamespaces(env, hostPid) {
  const round = (await readFile(join(env.HOME, 'rounds'), 'utf8')).trim()
  const mount = await readlink('/proc/self/ns/mnt')
  const windowMount = (await readFile(join(round, 'window-mount'), 'utf8')).trim()
  assert.equal(windowMount, mount)
  const profile = await readFile(join(round, 'window-profile'), 'utf8')
  assert.equal(profile, `--user-data-dir=${browserProfilePath(env)}\n`, '窗口必须且只能使用本轮固定的 Chromium 档案')
  const gameMount = (await readFile(join(env.HOME, 'game-mount'), 'utf8')).trim()
  assert.equal(gameMount, mount)
  const socket = (await readFile(join(round, 'download-socket'), 'utf8')).trim()
  // 用真实策略回执及 Linux 对端凭据确认下载连接命中宿主而非窗口。
  let peer
  try {
    peer = execFileSync('python3', ['-c', `import json, socket, struct, sys
with socket.socket(socket.AF_UNIX) as s:
    s.settimeout(3)
    s.connect(sys.argv[1])
    s.sendall(b'{"op":"cachePolicy"}\\n')
    assert "value" in json.loads(s.makefile().readline())
    print(struct.unpack("3i", s.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[0])`, socket], { encoding: 'utf8' })
  } catch (cause) {
    throw new Error('无法确认真实下载宿主的套接字凭据', { cause })
  }
  assert.equal(Number(peer), hostPid)
  assert.equal(await readlink(`/proc/${hostPid}/ns/mnt`), mount)
}

// 程序只在观察到 release 后退出；同步点分别验证开窗边界与最后一页排空。
// 第二次运行超过单批上限、低于采集器容量，磁盘核对可定位转发缺号。
const script = `#!/bin/sh
# 包括关闭原始捕获后的第二次启动，实际进程都应收到原参数和环境。
[ "$#" -eq 2 ] && [ "$1" = -windowed ] && [ "$2" = --token=gui-test-private-value ] && [ "$GUI_SESSION_TOKEN" = gui-private-env-value ] || exit 49
# 第二次启动有自己的标记，避免让正在测试的实时查看器把新记录当成回放。
if [ -f release ]; then
  # 同级编号覆盖跨批 FIFO；不靠分段休眠让队列追上生产者。
  awk 'BEGIN { for (i = 1; i <= 96; i++) printf "[Vulkan Loader] INFO: Opening /fixture/Driver 1/gui_game_burst_%03d.json\\n", i }'
  printf '%s\\n' "$GUI_SESSION_TOKEN" '[Vulkan Loader] INFO: Opening /fixture/Driver 1/gui_after_capture_disabled.json'
  exit 5
fi
printf '[Vulkan Loader] INFO: Opening /fixture/Driver 1/gui_before_watch.json\\n'
readlink /proc/self/ns/mnt > game-mount
: > ready
n=0
emitted=0
while [ ! -f release ]; do
  n=$((n+1)); [ "$n" -lt 600 ] || exit 42
  if [ "$emitted" -eq 0 ] && [ -f watch-ready ]; then
    # 由真实子进程发重复行；末行让组行器马上交付前两行。
    printf '%s\\n' '[Vulkan Loader] INFO: Opening /fixture/Driver 1/gui_watch_ready.json' '[Vulkan Loader] INFO: Opening /fixture/Driver 1/gui_watch_ready.json' 'warning: fixture_sync'
    emitted=1
  fi
  sleep .1
done
printf 'error: %s\\n    at probe_frame (/fixture/%s.js:1:1)\\n' "$2" "$GUI_SESSION_TOKEN" >&2
printf '%s\\n' "$GUI_SESSION_TOKEN" '[Vulkan Loader] INFO: Opening /fixture/Driver 1/gui_after_watch.json' >&2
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

export async function seedGame(env, program = script) {
  await connectUserManager(env.XDG_RUNTIME_DIR)
  // 有参数的保存与桌面窗口使用同一个 Node 解析器。
  const helperEnv = { ...env, SSMT4_RUNTIME_NODE: process.execPath }
  const helper = (args, input) => execFileSync(env.SSMT4_HOST_BINARY, args, { env: helperEnv, input, encoding:'utf8' })
  const { active } = JSON.parse(helper(['storage-bootstrap']))
  assert.equal(active.data, join(env.HOME, '.SSMT4-Linux'))
  assert.equal(active.config, join(active.data, 'config'))
  // 游戏库读取会按资源包重新登记。复用临时库里的登记，不手写会被同步删除的 SQLite 行。
  const [game] = JSON.parse(helper(['resource-update','games']))
  if (!game) throw new Error('隔离的游戏库未载入资源测试所需的登记项')
  const {id} = game
  const exe = join(env.HOME, 'gui-log-probe')
  try {
    await writeFile(exe, program, {mode:0o700})
    // 凭据全为夹具生成的数据；普通日志不应出现，私有原始文件仍能逐字核对。
    helper(['ui-game-profile', 'save', id], JSON.stringify({info:{displayName:'gui-log-probe',extension:'keep'},runtime:{mode:'native'},
      launch:{executable:exe,cwd:env.HOME,args:'-windowed --token=gui-test-private-value',
        env:[{key:'PROBE_MODE',value:'1'},{key:'GUI_SESSION_TOKEN',value:'gui-private-env-value'}]}}))
    helper(['ui-preferences','home-games','add',id])
  } catch (cause) { throw new Error('无法给临时游戏库配置原生测试程序', {cause}) }
  return { id, logs: join(active.data, 'logs') }
}
