import { bindMigoto } from '../../library/migoto.mjs'
import { attachDiagnostics } from '../../shared/operation.mjs'
import { ipcWindow, nativeWorkspace } from './coverage-ipc.mjs'

// 助手把收到的载荷交给用例核对；所有数据都只生存在临时工作区。
// 两种故障区分进程失败与正常退出后的回执解析失败。
// 调用清单不含正文；拒绝的请求不能产生任何助手记录。
const program = `
  test "$#:$1" = '2:ui-migoto'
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
    printf '{"runtime":"%s","directory":"%s","snapshot":%s}\\n' "$SSMT4_RUNTIME_NODE" "$PWD" "$body"
  else
    printf '{"action":"%s","value":%s}\\n' "$2" "$body"
  fi
`

export const game = 'wwmi', task = '9007199254740993'
export const failed = { error: '无法访问桌面 3DMigoto 配置服务。' }

export async function migotoWindow(t, chooseModSource, script = program) {
  const workspace = await nativeWorkspace(t, script)
  const view = ipcWindow(), events = []
  // 真实操作应生成诊断标识，脚本可用该标识关联发生在原生边界的错误。
  attachDiagnostics(view.contents, { electron: entry => events.push(entry), native: entry => events.push(entry) })
  bindMigoto(view.contents, view.page, { root: workspace.root, chooseModSource })
  return { ...view, ...workspace, events, request: (...args) => view.invoke('ssmt4:migoto', ...args) }
}
