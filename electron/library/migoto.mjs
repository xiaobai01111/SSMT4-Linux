import { boundedObject } from '../shared/diagnostic-input.mjs'
import { lstat } from 'node:fs/promises'
import { isAbsolute } from 'node:path'
import { executeNative } from '../shared/helper-error.mjs'
import { helperPath } from '../shared/helper.mjs'
import { authorizedFrame, validGameId } from '../shared/ipc.mjs'
import { bindOperation } from '../shared/business-ipc.mjs'

const failure = '无法访问桌面 3DMigoto 配置服务。'
const unavailable = { error: failure }
const oversized = { error: '3DMigoto 配置超过 64 KiB。' }
// 只排除主进程自己的验证拒绝，助手返回的同形错误仍要自动采集。
const skipReply = reply => reply == null || reply === unavailable || reply === oversized
const limit = 64 * 1024
// 只读请求走轮询诊断，是否允许携带正文则由另一份动作白名单决定。
const queries = new Set(['read', 'local', 'releases'])
const bodyActions = new Set(['save', 'local', 'releases', 'deploy', 'undeploy', 'mods', 'remote-mods', 'mod-folder',
  'inspect-mod-assets', 'open-mod-assets'])
const deploymentModes = new Set(['dx11', 'dx12', 'zzmidx12', 'wwmi-dx12'])
const validVersion = value => typeof value === 'string' && (value === '' || /^[a-zA-Z0-9][\w.+-]{0,127}$/.test(value))
const validTask = task => typeof task === 'string' && /^[1-9]\d{0,18}$/.test(task)

// 本地工作区必须携带上次所见的任务号；重装不应把旧选择作用到新安装。
function validModRequest({ game, task, operation }, count) {
  if (count !== 3 || !validGameId(game) || !validTask(task)
    || !operation || Object.getPrototypeOf(operation) !== Object.prototype) return false
  const fields = Object.keys(operation).length
  if (operation.kind === 'list') return fields === 1
  if (operation.kind === 'import') return fields === 2 && typeof operation.enabled === 'boolean'
  if (operation.kind === 'import-archive') return fields === 1
  return operation.kind === 'change' && fields === 3 && ['enable', 'disable', 'uninstall'].includes(operation.action)
    && Array.isArray(operation.ids) && operation.ids.length > 0
    && operation.ids.every(id => typeof id === 'string' && id.length <= 512)
}

// 页面只传站点标识和稳定编号，不可指定下载 HTTP 地址或目标路径。
const providers = new Set(['gamebanana', 'nexus'])
const positiveId = value => Number.isSafeInteger(value) && value > 0
const validSearch = ({ query, page }) => typeof query === 'string' && Buffer.byteLength(query) <= 256
  && positiveId(page) && page <= 10000

function validRemoteOperation(op) {
  const { kind, provider, item, token } = op
  const fields = Object.keys(op).length
  if (kind === 'sources' || kind === 'clear-nexus-token') return fields === 1
  if (kind === 'save-nexus-token') return fields === 2 && typeof token === 'string' && /^[!-~]{1,256}$/.test(token)
  if (!providers.has(provider)) return false
  if (kind === 'catalog') return fields === 4 && validSearch(op)
  return (kind === 'details' || kind === 'description') && fields === 3 && positiveId(item)
}

function validRemoteModRequest({ game, operation }, count) {
  return count === 2 && validGameId(game) && operation != null
    && Object.getPrototypeOf(operation) === Object.prototype && validRemoteOperation(operation)
}

function validModFolder({ game, task, id }, count) {
  if (!validGameId(game) || !validTask(task)) return false
  // 条目标识是扫描回执里的不透明键。根目录请求省略 id，从不接受前端提供的路径。
  if (id === undefined) return count === 2
  return count === 3 && typeof id === 'string' && id.length > 0 && id.length <= 512 && !id.includes('/')
}

const validAssetTarget = ({ game, task }, count) => count === 2 && validGameId(game) && validTask(task)

// 本地和远程的正文契约独立于导入器设置，也不能从配置表获取路径。
const modValidators = new Map([['mods', validModRequest], ['remote-mods', validRemoteModRequest], ['mod-folder', validModFolder],
  ['inspect-mod-assets', validAssetTarget], ['open-mod-assets', validAssetTarget]])

function validBody(action, body) {
  if (!boundedObject(body, limit)) return false
  if (action === 'save') return true
  // 页面只提交受控的来源或部署版本标识，实际路径由原生端解析。
  const count = Object.keys(body).length
  const validateMod = modValidators.get(action)
  if (validateMod) return validateMod(body, count)
  if (action === 'local' || action === 'releases') return count === 1 && validGameId(body.source)
  if (!validGameId(body.importer) || !validTask(body.taskId) || !deploymentModes.has(body.mode)) return false
  if (action === 'undeploy') return count === 3
  const { packages } = body
  return count === 4 && packages != null && Object.getPrototypeOf(packages) === Object.prototype
    && Object.keys(packages).length === 2 && validVersion(packages.library) && validVersion(packages.importer)
}

export function bindMigoto(contents, page, { root, chooseModSource, openPath }) {
  bindOperation(contents, { page, channel: 'ssmt4:migoto', denied: unavailable }, (event, action, ...args) => {
    const hasBody = bodyActions.has(action)
    if (hasBody ? args.length !== 1 || !validBody(action, args[0]) : action !== 'read' || args.length !== 0)
      return unavailable
    const [body] = args
    // 保存设置的任意字段不能冒充游戏或任务标识，只有这些动作已经核实了身份。
    const target = modValidators.has(action) ? body : undefined
    const kind = target?.operation?.kind
    const choosing = action === 'mods' && ['import', 'import-archive'].includes(kind)
    // 对象预算限制遍历开销，序列化后另按 UTF-8 字节执行 stdin 上限。
    const input = hasBody && !choosing ? JSON.stringify(body) : undefined
    if (input !== undefined && Buffer.byteLength(input) > limit) return oversized
    let message
    return {
      module: 'migoto', event: action, code: 'MIGOTO_SETTINGS', gameId: target?.game, taskId: target?.task,
      polling: queries.has(action) || ['list', 'sources', 'catalog', 'details', 'description'].includes(kind),
      skip: skipReply,
      failure: error => ({ message: message ?? (error?.native ? error.message : failure) }),
      run: async operationId => {
        let payload = input
        // 路径由主进程选择并注入 stdin，页面没有直接导入任意路径的权限。
        if (choosing) {
          const { canceled, filePaths } = await chooseModSource(kind)
          if (canceled) return null
          if (!filePaths[0] || !authorizedFrame(contents, page, event)) return unavailable
          payload = JSON.stringify({ ...body, operation: { ...body.operation, path: filePaths[0] } })
          if (Buffer.byteLength(payload) > limit) return oversized
        }
        // 部署必须由 Electron 的 Node 运行时校验文件；其余请求不启动该执行器。
        const { stdout } = await executeNative(helperPath(root), ['ui-migoto', action], {
          cwd: root, input: payload, maxBuffer: 8 * 1024 * 1024,
          env: action === 'deploy' ? { SSMT4_RUNTIME_NODE: process.execPath } : undefined,
        }, operationId)
        const reply = JSON.parse(stdout)
        if (typeof reply?.error === 'string' || !['mod-folder', 'open-mod-assets'].includes(action)) return reply
        // 助手退出后目录可能被移除或换成文件，不能将普通文件交给系统执行。
        if (typeof reply?.path !== 'string' || !isAbsolute(reply.path) || !(await lstat(reply.path)).isDirectory())
          throw new Error('Mod 目录回执无效。')
        if (!authorizedFrame(contents, page, event)) return unavailable
        const reason = await openPath(reply.path)
        if (reason) {
          message = '系统文件管理器无法打开 Mod 目录。'
          throw new Error(reason)
        }
        return reply
      },
    }
  })
}
