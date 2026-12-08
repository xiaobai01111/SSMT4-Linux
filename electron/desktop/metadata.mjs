import { writeFileSync } from 'node:fs'
import { isAbsolute, join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { helperPath } from '../shared/helper.mjs'
import { executeNative, parseNativeReply } from '../shared/helper-error.mjs'
import { bindOperation } from '../shared/business-ipc.mjs'
import { authorizedFrame } from '../shared/ipc.mjs'
import { bindCheckControl, checkReport } from './recovery-check.mjs'
import { browserOfflineCheck, browserSourceCheck, exact, isProfileOrigin, metadataCommand, rebuildActions, uuid } from './metadata-protocol.mjs'
import { browserCheckReply, metadataFailure, publicReply } from './metadata-reply.mjs'

const observesBrowser = ['check', 'plan', 'rebuild']
const sessionFlags = ['needsAttention', 'resourceMissing', 'databaseReady', 'observeBrowser', 'reportAttention']

const validSessionProfile = value => ['normal', 'recovery'].includes(value.mode)
  && typeof value.profile === 'string' && isAbsolute(value.profile)

// 这份回执先于 Chromium 就绪，档案无效时必须拒绝启动，不能回落到默认档案。
// UUID 和绝对档案路径绑定本次宿主会话；恢复模式严禁观测原浏览器档案。
function handshake(raw) {
  const value = JSON.parse(raw)
  if (!uuid.test(value?.sessionId ?? '') || !validSessionProfile(value)) throw new Error('元数据会话回执无效')
  const flagsValid = sessionFlags.every(key => typeof value[key] === 'boolean')
  const canObserve = value.mode !== 'recovery' || !value.observeBrowser
  const reasonValid = value.reason == null || typeof value.reason === 'string'
  if (!flagsValid || !canObserve || !reasonValid) throw new Error('元数据会话回执无效')
  return value
}

export function openMetadataSession() {
  // Rust 持有租约，并在真实窗口退出后核对本轮封存回执。
  const state = handshake(process.env.SSMT4_METADATA_HANDSHAKE)
  const marker = process.env.SSMT4_METADATA_CLOSED_FILE
  if (!marker || !isAbsolute(marker)) throw new Error('托管会话缺少关闭回执路径')
  return { ...state, close: async clean => { if (clean) writeFileSync(marker, state.sessionId, { flag: 'wx', mode: 0o600 }) } }
}

function browserTarget(root, target) {
  if (!exact(target, ['origin']) || !isProfileOrigin(target.origin)) return null
  // 静态来源固定到打包入口，宿主只返回来源标识，不能替换该文件。
  const address = target.origin === 'file://' ? pathToFileURL(join(root, '.output/public/index.html')) : new URL(target.origin)
  return address.port === '0' ? null : { address: address.href, storageKey: target.origin + '/' }
}

// 读取上限与原生 stdin 一致；只接受 Chromium 返回的完整文本。
const snapshotAllowed = input => typeof input === 'string' && Buffer.byteLength(input) <= 16 * 1024 * 1024

// 当前报告只授权这一次读取；每个跨进程阶段结束后都复核原主帧。
async function checkBrowserSource({ root, session, ids, read, current, id }) {
  const unavailable = { value: { outcome: 'unavailable' } }
  const options = { cwd: root, encoding: 'utf8', maxBuffer: 8 * 1024 * 1024, timeout: 12000 }
  // 两次原生命令都绑定当前会话、来源摘要和报告。原始快照只经 stdin。
  const query = async (command, input) => {
    if (!current()) return null
    const args = ['ui-metadata', command, session.sessionId, ...ids]
    const { stdout } = await executeNative(helperPath(root), args, { ...options, input }, id)
    return parseNativeReply(stdout)
  }
  try {
    const target = await query('browser-source-target')
    if (!current()) return unavailable
    const source = browserTarget(root, target)
    if (!source) {
      return exact(target, ['outcome']) && target.outcome === 'busy' ? { value: { outcome: 'busy' } } : unavailable
    }
    const input = await read(source)
    if (!snapshotAllowed(input)) return unavailable
    const receipt = await query('browser-source-result', input)
    return current() && receipt !== null ? { value: browserCheckReply(receipt, session) } : unavailable
  } catch {
    // 失败不能伪装成读取到空档案，也不把地址、正文或 Chromium 错误交给页面。
    return unavailable
  }
}

// 离线核对与历史来源探测不同：只有后者需要当前 Chromium 档案。
const canReadBrowserSource = (session, read) =>
  session.mode === 'normal' && session.observeBrowser && !session.profileIssue && read

export function bindMetadata(contents, page, { root, session, restart, checkBrowser, readBrowserSource }) {
  const beginCheck = bindCheckControl(contents, page)
  // 同一页面的复查、计划、重建、取消与重启串行，避免跨报告顺序提交。
  bindOperation(contents, { page, channel: 'ssmt4:metadata', serial: true }, (event, ...args) => {
    const allowed = metadataCommand(args)
    if (!allowed) return null
    const [action] = allowed
    const sourceCheck = action === browserSourceCheck
    if (sourceCheck && !canReadBrowserSource(session, readBrowserSource)) return null
    const manual = action === 'check' && args.length === 2
    // 人工复查必须先取得独占取消槽，再进入写者队列。
    const job = manual && beginCheck(args[1])
    if (manual && !job) return null
    return {
      module: 'metadata', event: action, code: 'ELECTRON_METADATA', polling: action === 'status' || action === 'history',
      skip: result => result == null || result.errorCode === 'METADATA_CHECK_CANCELLED'
        || ((sourceCheck || action === browserOfflineCheck) && ['busy', 'unavailable'].includes(result.value?.outcome)),
      failure: error => ({
        message: error.errorCode === 'METADATA_REPORT_STALE' ? '报告已过期，请重新校验并选择。' : '数据恢复操作失败。',
        errorCode: error.errorCode ?? 'METADATA_OPERATION_FAILED',
      }),
      onFailure: (reply, error) => metadataFailure(action, reply, error),
      run: id => run(id).finally(() => job && job.finish()),
    }

    async function run(id) {
      if (sourceCheck) return checkBrowserSource({
        root, session, ids: allowed.slice(1), read: readBrowserSource, id,
        current: () => !contents.isDestroyed() && authorizedFrame(contents, page, event),
      })
      // 只有选择类命令需要正文；状态、历史及副本修复参数仍在 argv。
      const selection = action === 'plan' || rebuildActions.includes(action) ? args[1] : undefined
      const input = selection && JSON.stringify(selection)
      const query = action === 'restart' ? ['status'] : allowed
      // 浏览器观测失败可继续走原生复查，但必须明确标记浏览器项不可用。
      if (session.mode === 'normal' && observesBrowser.includes(action)) {
        const fresh = !job?.stopped && await Promise.resolve().then(() => checkBrowser(manual)).catch(() => false)
        if (fresh !== true) query.push('--browser-unavailable')
      }
      return finishReport(query, input, id)
    }

    async function finishReport(query, input, id) {
      const options = { cwd: root, encoding: 'utf8', maxBuffer: 8 * 1024 * 1024, input }
      // 可取消检查独占它自己的子进程；其它操作沿用原生失败回执解析。
      let report
      if (job) {
        const reply = await checkReport(helperPath(root), { query, options, id }, job)
        if ('error' in reply) return reply
        report = reply.value
      } else {
        const { stdout } = await executeNative(helperPath(root), ['ui-metadata', ...query], options, id)
        report = parseNativeReply(stdout)
      }
      const value = publicReply(action, report, session)
      // 重启不接收路径或计划内容，只在宿主当前确认存在待办时提交。
      if (action === 'restart' && value.pending === true) await restart()
      return { value }
    }
  })
}
