import assert from 'node:assert/strict'
import { readdir, symlink } from 'node:fs/promises'
import { bindModManagement } from '../../../electron/ipc/library/mod-management.mjs'
import { attachDiagnostics } from '../../../electron/transport/log/operation.mjs'
import { ipcWindow, nativeWorkspace } from './coverage-ipc.mjs'
import { host } from './native.mjs'

// 助手把收到的载荷交给用例核对；所有数据都只生存在临时工作区。
// 两种故障区分进程失败与正常退出后的回执解析失败。
// 调用清单不含正文；拒绝的请求不能产生任何助手记录。
const program = `
  test "$#:$1" = '2:ui-mod-management'
  printf '%s\\n' "$2" >> "$0.calls"
  # 读调用不等待 stdin；写入则必须使用 stdin，而不是可被枚举的命令参数。
  if [ "$2" = read ]; then echo '{"enabled":false}'; exit; fi
  body=$(cat)
  case "$body" in
    '{"fixture":"malformed"}') echo '{'; exit ;;
    '{"fixture":"missing"}')
      printf '{"operationId":"%s","level":"ERROR","cause":"安装登记已更新"}\\n' "$SSMT4_OPERATION_ID" >&2
      exit 65 ;;
  esac
  if [ "$2" = deploy ]; then
    printf '{"runtime":"%s","directory":"%s","snapshot":%s}\\n' "\${SSMT4_RUNTIME_NODE-}" "$PWD" "$body"
  else
    printf '{"action":"%s","value":%s}\\n' "$2" "$body"
  fi
`

export const modOrigin = { session: 'fixture-session', origin: 'file://' }
export const game = 'wwmi', task = '9007199254740993'
export const failed = { error: 'MOD_MANAGEMENT_UNAVAILABLE' }

export async function rejectedModRequests(t, chooseModSource, browserContext) {
  // 只有被移交给 Rust 的字段校验使用真实助手。独立 HOME 不继承机器上的游戏目录或配置。
  const view = await migotoWindow(t, chooseModSource, `
    exec env -i HOME="$PWD" SSMT4_NATIVE_LOG_PIPE=1 SSMT4_OPERATION_ID="$SSMT4_OPERATION_ID" "$0.host" "$@"
  `, browserContext)
  await symlink(host, view.binary + '.host')
  return async (action, body) => {
    const reply = await view.request(action, body)
    // 断言确实由 Rust 验证，不能用桥接器提前拒绝或助手缺失来冒充通过。
    assert.ok(reply.error)
    assert.ok(reply.operationId)
    const diagnostic = view.events.find(entry => entry.operationId === reply.operationId)
    assert.equal(diagnostic?.module, 'ui-mod-management')
    // 启动时会初始化位置绑定，但非法 Mod 请求不能创建业务库、密钥或游戏任务。
    const entries = await readdir(view.root, { recursive: true })
    assert.deepEqual(entries.filter(name => /\/(?:data|Game|nexus\.token|ssmt4\.sqlite3)$/.test(name)), [])
  }
}

export async function migotoWindow(t, chooseModSource, script = program, browserContext = () => modOrigin) {
  const workspace = await nativeWorkspace(t, script)
  const view = ipcWindow(), events = []
  // 真实操作应生成诊断标识，脚本可用该标识关联发生在原生边界的错误。
  attachDiagnostics(view.contents, { electron: entry => events.push(entry), native: entry => events.push(entry) })
  bindModManagement(view.contents, view.page, { root: workspace.root, chooseModSource, browserContext })
  return { ...view, ...workspace, events, request: (...args) => view.invoke('ssmt4:mod-management', ...args) }
}
