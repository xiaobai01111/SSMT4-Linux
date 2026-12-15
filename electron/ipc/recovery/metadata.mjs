import { isAbsolute, join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { requestNative } from '../../transport/native.mjs'
import { bindOperation } from '../request.mjs'
import { checkReport } from '../../transport/check-report.mjs'
import {
  browserCheckReply, browserOfflineCheck, browserSourceCheck, documentPermit, exact, isProfileOrigin, metadataCommand,
  metadataFailure, publicReply, restartReply, uuid,
} from './metadata-protocol.mjs'

const reportOptions = { encoding: 'utf8', maxBuffer: 8 * 1024 * 1024 }
const observesBrowser = ['check', 'plan', 'rebuild']
const sessionFlags = ['needsAttention', 'resourceMissing', 'databaseReady', 'observeBrowser', 'reportAttention']

const validSessionProfile = value => ['normal', 'recovery'].includes(value.mode)
  && typeof value.profile === 'string' && isAbsolute(value.profile)

// 这份回执先于 Chromium 就绪，档案无效时必须拒绝启动，不能回落到默认档案。
// UUID 和绝对档案路径绑定本次宿主会话；恢复模式严禁观测原浏览器档案。
function handshake(raw) {
  const value = JSON.parse(raw)
  if (!uuid(value?.sessionId) || !validSessionProfile(value)) throw new Error('元数据会话回执无效')
  const flagsValid = sessionFlags.every(key => typeof value[key] === 'boolean')
  const canObserve = value.mode !== 'recovery' || !value.observeBrowser
  const reasonValid = value.reason == null || typeof value.reason === 'string'
  // 恢复提示只能绑定未选定活动声明的握手，不能同时要求窗口读取该声明。
  if (!flagsValid || !canObserve || !reasonValid || !validRuntimeFlags(value)) throw new Error('元数据会话回执无效')
  return value
}

function validRuntimeFlags(value) {
  const { runtimeSnapshot, runtimeUnavailable } = value
  return (runtimeSnapshot === undefined || typeof runtimeSnapshot === 'boolean')
    && (runtimeUnavailable === undefined || typeof runtimeUnavailable === 'boolean')
    && !(runtimeSnapshot && runtimeUnavailable)
}

export function openMetadataSession() {
  // Rust 持有租约，并在真实窗口退出后核对本轮封存回执。
  return handshake(process.env.SSMT4_METADATA_HANDSHAKE)
}

function browserTarget(root, target) {
  if (!exact(target, ['origin']) || !isProfileOrigin(target.origin)) return null
  // 静态来源固定到打包入口，宿主只返回来源标识，不能替换该文件。
  const address = target.origin === 'file://' ? pathToFileURL(join(root, '.output/public/index.html')) : new URL(target.origin)
  return { address: address.href, storageKey: target.origin + '/' }
}

// 读取上限与原生 stdin 一致；只接受 Chromium 返回的完整文本。
const snapshotAllowed = input => typeof input === 'string' && Buffer.byteLength(input) <= 16 * 1024 * 1024

// 当前报告只授权这一次读取；每个跨进程阶段结束后都复核原主帧。
async function checkBrowserSource({ root, session, ids, read, current, id }) {
  const unavailable = { value: { outcome: 'unavailable' } }
  // 两次原生命令都绑定当前会话、来源摘要和报告。原始快照只经 stdin。
  const query = (command, input) => requestNative(root, ['ui-metadata', command, session.sessionId, ...ids],
    { ...reportOptions, timeout: 12000, input }, id)
  try {
    const target = await query('browser-source-target')
    if (!current()) return unavailable
    const source = browserTarget(root, target)
    if (!source) {
      return exact(target, ['outcome']) && target.outcome === 'busy' ? { value: { outcome: 'busy' } } : unavailable
    }
    const input = await read(source)
    if (!current() || !snapshotAllowed(input)) return unavailable
    const receipt = await query('browser-source-result', input)
    return current() && receipt !== null ? { value: browserCheckReply(receipt) } : unavailable
  } catch {
    // 失败不能伪装成读取到空档案，也不把地址、正文或 Chromium 错误交给页面。
    return unavailable
  }
}

// 离线核对与历史来源探测不同：只有后者需要当前 Chromium 档案。
const canReadBrowserSource = (session, read) =>
  session.mode === 'normal' && session.observeBrowser && !session.profileIssue && read

export function bindMetadata(contents, page, { root, session, restart, checkBrowser, readBrowserSource, presentMetadata = value => value }) {
  let active
  // 同一文档只持有一个人工检查令牌。最终发布许可发出后，迟到的取消不能改写回执。
  const cancel = () => {
    if (!active || active.publishing) return false
    active.stopped = true
    return true
  }
  const permit = documentPermit(contents, page, cancel)
  bindOperation(contents, { page, channel: 'ssmt4:metadata:cancel-check' }, (_event, ...args) => {
    const matches = args.length === 1 && args[0] === active?.token && active?.current()
    return { value: { requested: Boolean(matches && cancel()) } }
  })

  // 恢复写者串行执行，但取消通道不能排在检查任务之后。
  bindOperation(contents, { page, channel: 'ssmt4:metadata', serial: true }, (event, ...args) => {
    const command = metadataCommand(args)
    const current = permit(event)
    if (!command || !current()) return null
    const { query, token, input } = command
    const [action] = query
    const sourceCheck = action === browserSourceCheck
    if (sourceCheck && !canReadBrowserSource(session, readBrowserSource)) return null
    // 排队时就占用令牌，在任何原生读取之前也可取消。
    if (token && active) return null
    const job = token && { token, current, stopped: false, publishing: false }
    if (job) active = job
    return {
      module: 'metadata', event: action, code: 'ELECTRON_METADATA', polling: action === 'status' || action === 'history',
      skip: result => result == null || result.errorCode === 'METADATA_CHECK_CANCELLED'
        || ((sourceCheck || action === browserOfflineCheck) && ['busy', 'unavailable'].includes(result.value?.outcome)),
      // 页面按原生错误码翻译过期等原因，桥只给没有错误码的失败提供固定兜底。
      failure: error => ({ message: 'METADATA_OPERATION_FAILED', errorCode: error.errorCode ?? 'METADATA_OPERATION_FAILED' }),
      onFailure: (reply, error) => current() ? metadataFailure(action, reply, error) : null,
      run: async id => {
        try {
          // 排队期间也可能换页。新文档不得发起旧请求，或取得其私有观测。
          if (!current()) return null
          const reply = sourceCheck
            ? await checkBrowserSource({ root, session, ids: query.slice(1), read: readBrowserSource, id, current })
            : await fetchReport(id)
          return reply?.value ? { value: presentMetadata(reply.value) } : reply
        } finally {
          if (job) active = undefined
        }
      },
    }

    async function fetchReport(id) {
      // 未取得 Chromium 的本次观测时须明确告知 Rust，不能假定空快照。
      if (session.mode === 'normal' && observesBrowser.includes(action)) {
        const fresh = !job?.stopped && await Promise.resolve().then(() => checkBrowser(Boolean(job))).catch(() => false)
        if (!current()) return null
        if (fresh !== true) query.push('--browser-unavailable')
      }
      const reply = await exchange(id)
      if (!current()) return null
      if ('error' in reply) return reply
      const project = value => publicReply(action, value)
      const value = action === 'restart' ? await restartReply(reply.value, project, restart) : project(reply.value)
      return { value }
    }

    // 可取消检查独占双向管道，普通请求仅交换一次 JSON。
    async function exchange(id) {
      if (job) return checkReport(root, { query, maxBuffer: reportOptions.maxBuffer, id }, job)
      return { value: await requestNative(root, ['ui-metadata', ...query], { ...reportOptions, input }, id) }
    }
  })
}
